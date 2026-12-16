//! SQL 方言：把 `?` 占位符改写成 PostgreSQL 的 `$1 $2 …`
//!
//! ── 为什么由中间层翻译，而不是让应用改写 SQL ─────────────────────
//!
//! `qi-web/docs/多数据库设计.md` 4.1：现有 12+ 个 qi 应用里 45 处 SQL 全部用 `?`
//! （`VALUES (?, ?, ?)`、`WHERE 用户id = ?`）。SQLite 和 MySQL 认 `?`，PostgreSQL
//! 只认 `$n`。JDBC / PDO 的做法是对外永远 `?`、由驱动翻译；Go `database/sql` 和
//! Python DB-API 把方言暴露给用户（`$1` vs `?`、`paramstyle`），公认是败笔。
//! 这里跟 JDBC 走，于是那 45 处一行都不用改。
//!
//! ── 为什么不能无脑 replace ───────────────────────────────────────
//!
//! `?` 可能出现在字符串字面量、双引号标识符、注释、美元引用串里，那些位置的 `?`
//! 改掉就是静默改坏 SQL（最坏情况是把用户数据里的问号变成参数）。所以逐字节扫描，
//! 维护「普通 / 单引号串 / 定界标识符 / 行注释 / 块注释 / 美元引用」状态，
//! 只在普通状态下替换。
//!
//! ── jsonb 的 `?` `?|` `?&` 运算符：业界怎么解决的 ─────────────────
//!
//! PG 的 jsonb「键是否存在」运算符恰好也写作 `?`，和占位符字面上无法区分
//! （`WHERE 配置 ? 'k'` vs `WHERE 名 = ?`）。调研结论：
//!
//! * **pgjdbc** —— 不猜。`?` 一律当占位符，要写运算符就双写成 `??`，驱动再还原成
//!   单个 `?`（pgjdbc/pgjdbc#643）。
//! * **PHP PDO_PGSQL** —— 后来抄了 pgjdbc 这套 `??` 转义。
//! * **Perl DBD::Pg** —— 走的是 `\?` 转义（另一套，未成主流）。
//! * **ODBC** —— 干脆不支持，ODBC 规范里 `?` 就是参数。
//! * **tokio-postgres / sqlx / pgx** —— 根本不做翻译，原生就写 `$n`，绕开了整个问题。
//! * **官方出路** —— 用函数形式 `jsonb_exists(列,'k')` / `jsonb_exists_any` /
//!   `jsonb_exists_all` 代替运算符，ORM 场景推荐这条。
//!
//! 本实现取 pgjdbc/PDO 的多数派方案，判定规则如下：
//!
//! 1. `??` → 一个字面 `?`（jsonb exists 运算符的转义），`??|` `??&` 同理。
//!    只支持这一种转义：再加 `\?` 会让 `\??` 变得没法解释。
//! 2. 裸的 `?|` / `?&` → **报错**。这两个在 PG 里是不可拆的单个运算符 token，
//!    但改成 `$n|` `$n&` 又能被 PG 解析成「参数 位或/位与 某值」，属于会静默算错的
//!    那一类，宁可报错也不猜（设计文档风险表的要求）。错误信息里给出两条出路。
//! 3. `@?`（jsonpath exists）原样保留、不占参数序号：`@` 后面在三种方言里都不可能
//!    是一个值的位置，不存在歧义。
//! 4. 其余裸 `?` 一律当占位符。**猜错也不会静默算错数据**：jsonb 的 `?` 被改成
//!    `列 $1 'k'` 在 PG 里是语法错误，会当场报错；反过来漏改的 `?` 在 PG 里同样是
//!    语法错误。两个方向都是响亮的失败，这正是敢定这条默认规则的原因。
//! 5. 整条 SQL 里一个 `?` 都没有 → 原样返回，一个字节都不动（PG 原生 `$n` SQL
//!    经过本层必须完全无损）。
//! 6. `$n` 与 `?` 混用 → 报错。序号会撞车，与其编号错乱不如让人改 SQL。

// 函数名里嵌了 ASCII 的 PG，rustc 会以为是驼峰
#![allow(non_snake_case)]

/// 标识符里可以出现的字节。用来判断 `E'…'` 里的 E 是转义串前缀，还是某个名字的末字符
/// （`价格E'x'` 不存在，但 `表E` 后面紧跟串的写法要防）。
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// 把 `?` 占位符改写成 PostgreSQL 的 `$1 $2 …`
///
/// 返回改写后的 SQL；遇到不该改的位置原样保留。无法可靠判定时返回 `Err`。
pub fn rewrite_to_pg_placeholders(sql: &str) -> Result<String, String> {
    rewrite_to_pg_placeholders_counted(sql).map(|(rewritten, _)| rewritten)
}

/// 同 [`改写为PG占位符`]，另外给出本次改写产生的占位符个数。
///
/// 驱动层拿它校验实参个数 —— 传少了直接读到垃圾寄存器这种事在本仓已经出过一次。
/// 注意：SQL 本来就是 `$n` 写法（不含 `?`）时个数为 0，因为那种 SQL 不经过改写。
pub fn rewrite_to_pg_placeholders_counted(sql: &str) -> Result<(String, usize), String> {
    let bytes = sql.as_bytes();
    if !bytes.contains(&b'?') {
        return Ok((sql.to_string(), 0));
    }

    let length = bytes.len();
    let mut out: Vec<u8> = Vec::with_capacity(length + 8);
    let mut i = 0usize;
    let mut seq = 0usize;
    let mut has_dollar_placeholder = false;

    while i < length {
        let c = bytes[i];
        match c {
            b'\'' => i = copy_single_quoted(bytes, i, &mut out, false)?,

            // E'…' / e'…'：PG 里只有这种串认反斜杠转义，普通 '…' 不认
            // （standard_conforming_strings 默认 on）。区分开才能正确判断串在哪结束。
            b'E' | b'e'
                if i + 1 < length
                    && bytes[i + 1] == b'\''
                    && (i == 0 || !is_ident_byte(bytes[i - 1])) =>
            {
                out.push(c);
                i = copy_single_quoted(bytes, i + 1, &mut out, true)?;
            }

            b'"' => i = copy_delimited_ident(bytes, i, &mut out, b'"')?,

            // 反引号是 MySQL 的标识符定界符。这层输出是给 PG 的、按说不该出现，
            // 但同一条 SQL 常量在应用里可能两个后端共用，跳过它有益无害。
            b'`' => i = copy_delimited_ident(bytes, i, &mut out, b'`')?,

            b'-' if i + 1 < length && bytes[i + 1] == b'-' => {
                i = copy_line_comment(bytes, i, &mut out)
            }

            b'/' if i + 1 < length && bytes[i + 1] == b'*' => {
                i = copy_block_comment(bytes, i, &mut out)?
            }

            b'$' => {
                if i + 1 < length && bytes[i + 1].is_ascii_digit() {
                    has_dollar_placeholder = true;
                    out.push(b'$');
                    i += 1;
                    while i < length && bytes[i].is_ascii_digit() {
                        out.push(bytes[i]);
                        i += 1;
                    }
                } else if let Some(tag_end) = dollar_quote_start(bytes, i) {
                    i = copy_dollar_quoted(bytes, i, tag_end, &mut out)?;
                } else {
                    out.push(b'$');
                    i += 1;
                }
            }

            // jsonpath exists：`数据 @? '$.a'`
            b'@' if i + 1 < length && bytes[i + 1] == b'?' => {
                out.extend_from_slice(b"@?");
                i += 2;
            }

            b'?' => match bytes.get(i + 1).copied() {
                Some(b'?') => {
                    // pgjdbc/PDO 的转义：?? 还原成一个字面 ?（jsonb exists 运算符）
                    out.push(b'?');
                    i += 2;
                }
                Some(b'|') | Some(b'&') => {
                    return Err(format!(
                        "SQL 里出现裸的 `?{}`，无法判断是 jsonb 运算符还是占位符：\
                         写成 `??{}` 转义，或改用 jsonb_exists_any / jsonb_exists_all 函数",
                        bytes[i + 1] as char,
                        bytes[i + 1] as char
                    ));
                }
                _ => {
                    seq += 1;
                    out.push(b'$');
                    out.extend_from_slice(seq.to_string().as_bytes());
                    i += 1;
                }
            },

            _ => {
                out.push(c);
                i += 1;
            }
        }
    }

    if has_dollar_placeholder && seq > 0 {
        return Err("同一条 SQL 里混用了 $n 与 ? 两种占位符，序号会撞车：请统一成 ?".to_string());
    }

    // 只在 ASCII 边界上切割和插入，多字节字符不会被劈开
    let rewritten = String::from_utf8(out).map_err(|_| "改写结果不是合法 UTF-8".to_string())?;
    Ok((rewritten, seq))
}

/// 抄一段 `'…'`。`起` 指向开头的单引号，返回结束引号之后的下标。
///
/// `双写转义` 是 SQL 标准的 `''`，任何方言都得认；`反斜杠转义` 只对 `E'…'` 开。
fn copy_single_quoted(
    bytes: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    backslash_escape: bool,
) -> Result<usize, String> {
    let length = bytes.len();
    out.push(b'\'');
    let mut j = start_pos + 1;
    while j < length {
        let c = bytes[j];
        if backslash_escape && c == b'\\' && j + 1 < length {
            out.push(c);
            out.push(bytes[j + 1]);
            j += 2;
            continue;
        }
        if c == b'\'' {
            if j + 1 < length && bytes[j + 1] == b'\'' {
                out.push(b'\'');
                out.push(b'\'');
                j += 2;
                continue;
            }
            out.push(b'\'');
            return Ok(j + 1);
        }
        out.push(c);
        j += 1;
    }
    Err("SQL 里有未闭合的字符串字面量（'）".to_string())
}

/// 抄一段定界标识符：`"…"`（SQL 标准 / PG）或 `` `…` ``（MySQL）。两者都用「双写」转义定界符。
fn copy_delimited_ident(
    bytes: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    bound: u8,
) -> Result<usize, String> {
    let length = bytes.len();
    out.push(bound);
    let mut j = start_pos + 1;
    while j < length {
        let c = bytes[j];
        if c == bound {
            if j + 1 < length && bytes[j + 1] == bound {
                out.push(bound);
                out.push(bound);
                j += 2;
                continue;
            }
            out.push(bound);
            return Ok(j + 1);
        }
        out.push(c);
        j += 1;
    }
    Err(format!("SQL 里有未闭合的定界标识符（{}）", bound as char))
}

/// 抄 `-- …` 到行尾。换行本身留给主循环，省得处理 `\r\n`。
fn copy_line_comment(bytes: &[u8], start_pos: usize, out: &mut Vec<u8>) -> usize {
    let mut j = start_pos;
    while j < bytes.len() && bytes[j] != b'\n' {
        out.push(bytes[j]);
        j += 1;
    }
    j
}

/// 抄 `/* … */`。PG 的块注释**可以嵌套**（和 C 不同），所以要数深度，
/// 否则 `/* a /* ? */ b */` 会在第一个 `*/` 就以为注释结束，把后面的 `?` 当占位符改掉。
fn copy_block_comment(bytes: &[u8], start_pos: usize, out: &mut Vec<u8>) -> Result<usize, String> {
    let length = bytes.len();
    let mut depth = 0usize;
    let mut j = start_pos;
    while j < length {
        if bytes[j] == b'/' && j + 1 < length && bytes[j + 1] == b'*' {
            depth += 1;
            out.extend_from_slice(b"/*");
            j += 2;
            continue;
        }
        if bytes[j] == b'*' && j + 1 < length && bytes[j + 1] == b'/' {
            depth -= 1;
            out.extend_from_slice(b"*/");
            j += 2;
            if depth == 0 {
                return Ok(j);
            }
            continue;
        }
        out.push(bytes[j]);
        j += 1;
    }
    Err("SQL 里有未闭合的块注释（/*）".to_string())
}

/// `起` 指向 `$`。若这里是美元引用串的开定界符（`$$` 或 `$标签$`），返回定界符之后的下标。
///
/// 标签首字符不能是数字 —— 正是这一条把 `$1` 挡在外面，让它继续被当作 PG 占位符。
fn dollar_quote_start(bytes: &[u8], start_pos: usize) -> Option<usize> {
    let length = bytes.len();
    let mut j = start_pos + 1;
    if j < length && bytes[j] == b'$' {
        return Some(j + 1);
    }
    if j >= length || bytes[j].is_ascii_digit() || !is_ident_byte(bytes[j]) {
        return None;
    }
    while j < length && is_ident_byte(bytes[j]) {
        j += 1;
    }
    if j < length && bytes[j] == b'$' {
        Some(j + 1)
    } else {
        None
    }
}

/// 抄 `$标签$ … $标签$`。内容一字不动 —— 里面通常是 PL/pgSQL 函数体，
/// 什么字符都可能有。
fn copy_dollar_quoted(
    bytes: &[u8],
    start_pos: usize,
    tag_end: usize,
    out: &mut Vec<u8>,
) -> Result<usize, String> {
    let delimiter = &bytes[start_pos..tag_end];
    let mut j = tag_end;
    while j + delimiter.len() <= bytes.len() {
        if &bytes[j..j + delimiter.len()] == delimiter {
            let end_idx = j + delimiter.len();
            out.extend_from_slice(&bytes[start_pos..end_idx]);
            return Ok(end_idx);
        }
        j += 1;
    }
    Err(format!(
        "SQL 里有未闭合的美元引用字符串（{}）",
        String::from_utf8_lossy(delimiter)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rw(sql: &str) -> String {
        rewrite_to_pg_placeholders(sql).unwrap()
    }

    // ── 基本 ──────────────────────────────────────────────

    #[test]
    fn test_empty_string() {
        assert_eq!(rw(""), "");
    }

    #[test]
    fn test_no_placeholder_unchanged() {
        let sql = "SELECT 1 FROM 用户 WHERE 启用 = TRUE";
        assert_eq!(rw(sql), sql);
    }

    #[test]
    fn test_existing_dollar_unchanged() {
        let sql = "SELECT * FROM 卡片 WHERE 用户id = $1 AND 状态 = $2";
        assert_eq!(rw(sql), sql);
        // 不含 ? 时不产生新占位符
        assert_eq!(rewrite_to_pg_placeholders_counted(sql).unwrap().1, 0);
    }

    #[test]
    fn test_single_qmark() {
        assert_eq!(rw("?"), "$1");
    }

    #[test]
    fn test_trailing_qmark() {
        assert_eq!(
            rw("SELECT * FROM 卡片 WHERE id = ?"),
            "SELECT * FROM 卡片 WHERE id = $1"
        );
    }

    #[test]
    fn test_multi_params_numbered() {
        assert_eq!(
            rw("INSERT INTO 卡片 (用户id, 标题, 内容) VALUES (?, ?, ?)"),
            "INSERT INTO 卡片 (用户id, 标题, 内容) VALUES ($1, $2, $3)"
        );
    }

    #[test]
    fn test_adjacent_operator_no_space() {
        assert_eq!(rw("WHERE a=? AND b=?"), "WHERE a=$1 AND b=$2");
    }

    #[test]
    fn test_count_matches_rewrite() {
        let (rewritten, item_count) =
            rewrite_to_pg_placeholders_counted("UPDATE t SET a=?, b=? WHERE id=?").unwrap();
        assert_eq!(rewritten, "UPDATE t SET a=$1, b=$2 WHERE id=$3");
        assert_eq!(item_count, 3);
    }

    // ── 字符串字面量 ──────────────────────────────────────

    #[test]
    fn test_qmark_in_single_quotes_ignored() {
        assert_eq!(
            rw("SELECT * FROM t WHERE 备注 = '真的吗？really?' AND id = ?"),
            "SELECT * FROM t WHERE 备注 = '真的吗？really?' AND id = $1"
        );
    }

    #[test]
    fn test_escaped_single_quote() {
        // 'it''s ?' 整体是一个串，里面的 ? 不能改
        assert_eq!(rw("SELECT 'it''s ?', ?"), "SELECT 'it''s ?', $1");
    }

    #[test]
    fn test_adjacent_strings() {
        assert_eq!(rw("SELECT 'a?' , 'b?' , ?"), "SELECT 'a?' , 'b?' , $1");
    }

    #[test]
    fn test_e_string_backslash_escape() {
        // E'it\'s ?' 里 \' 不结束串，? 仍在串内
        assert_eq!(rw(r"SELECT E'it\'s ?', ?"), r"SELECT E'it\'s ?', $1");
    }

    #[test]
    fn test_plain_string_no_backslash_escape() {
        // standard_conforming_strings=on：'a\' 到这里就结束了，后面的 ? 是占位符
        assert_eq!(rw(r"SELECT 'a\', ?"), r"SELECT 'a\', $1");
    }

    #[test]
    fn test_ident_ending_e_not_e_string() {
        // 列名 someE 后面紧跟一个普通串，别把 E 吃成前缀
        assert_eq!(rw(r"SELECT someE'a\', ?"), r"SELECT someE'a\', $1");
    }

    #[test]
    fn test_cjk_strings_and_cols_intact() {
        assert_eq!(
            rw("SELECT 标题 FROM 绘本 WHERE 作者 = '张三？' AND 页数 > ?"),
            "SELECT 标题 FROM 绘本 WHERE 作者 = '张三？' AND 页数 > $1"
        );
    }

    // ── 定界标识符 ────────────────────────────────────────

    #[test]
    fn test_qmark_in_double_quotes_ignored() {
        assert_eq!(
            rw(r#"SELECT "my?col" FROM t WHERE id = ?"#),
            r#"SELECT "my?col" FROM t WHERE id = $1"#
        );
    }

    #[test]
    fn test_escaped_double_quote() {
        assert_eq!(rw(r#"SELECT "a""?b" , ?"#), r#"SELECT "a""?b" , $1"#);
    }

    #[test]
    fn test_qmark_in_backticks_ignored() {
        assert_eq!(
            rw("SELECT `my?col` FROM t WHERE id = ?"),
            "SELECT `my?col` FROM t WHERE id = $1"
        );
    }

    // ── 注释 ──────────────────────────────────────────────

    #[test]
    fn test_qmark_in_line_comment_ignored() {
        assert_eq!(
            rw("SELECT 1 -- 这里有个 ? 不算\nWHERE id = ?"),
            "SELECT 1 -- 这里有个 ? 不算\nWHERE id = $1"
        );
    }

    #[test]
    fn test_line_comment_eof_no_newline() {
        assert_eq!(rw("SELECT ? -- 尾注释 ?"), "SELECT $1 -- 尾注释 ?");
    }

    #[test]
    fn test_qmark_in_block_comment_ignored() {
        assert_eq!(rw("SELECT /* ? 注释 */ ?"), "SELECT /* ? 注释 */ $1");
    }

    #[test]
    fn test_nested_block_comment() {
        assert_eq!(
            rw("SELECT /* 外 /* 内 ? */ 还在注释里 ? */ ?"),
            "SELECT /* 外 /* 内 ? */ 还在注释里 ? */ $1"
        );
    }

    #[test]
    fn test_slash_not_block_comment() {
        assert_eq!(
            rw("SELECT a / b WHERE id = ?"),
            "SELECT a / b WHERE id = $1"
        );
    }

    #[test]
    fn test_minus_not_line_comment() {
        assert_eq!(
            rw("SELECT a - b WHERE id = ?"),
            "SELECT a - b WHERE id = $1"
        );
    }

    // ── 美元引用串 ────────────────────────────────────────

    #[test]
    fn test_untagged_dollar_quote() {
        assert_eq!(
            rw("SELECT $$里面 ? 不改$$, ?"),
            "SELECT $$里面 ? 不改$$, $1"
        );
    }

    #[test]
    fn test_tagged_dollar_quote_inner_dollars() {
        assert_eq!(
            rw("DO $体$ BEGIN 随便 ? $$ 也不改 END $体$; SELECT ?"),
            "DO $体$ BEGIN 随便 ? $$ 也不改 END $体$; SELECT $1"
        );
    }

    #[test]
    fn test_lone_dollar_preserved() {
        assert_eq!(rw("SELECT '¥' || $ , ?"), "SELECT '¥' || $ , $1");
    }

    // ── jsonb 运算符 ──────────────────────────────────────

    #[test]
    fn test_double_qmark_escaped() {
        assert_eq!(
            rw("SELECT * FROM t WHERE 配置 ?? 'key' AND id = ?"),
            "SELECT * FROM t WHERE 配置 ? 'key' AND id = $1"
        );
    }

    #[test]
    fn test_double_qmark_pipe_and_amp() {
        assert_eq!(
            rw("WHERE 配置 ??| ARRAY['a'] AND id = ?"),
            "WHERE 配置 ?| ARRAY['a'] AND id = $1"
        );
        assert_eq!(
            rw("WHERE 配置 ??& ARRAY['a'] AND id = ?"),
            "WHERE 配置 ?& ARRAY['a'] AND id = $1"
        );
    }

    #[test]
    fn test_bare_qmark_pipe_errors() {
        let err_val = rewrite_to_pg_placeholders("WHERE 配置 ?| ARRAY['a']").unwrap_err();
        assert!(err_val.contains("jsonb"), "{}", err_val);
        assert!(err_val.contains("??|"), "{}", err_val);
    }

    #[test]
    fn test_bare_qmark_amp_errors() {
        assert!(rewrite_to_pg_placeholders("WHERE 配置 ?& ARRAY['a']").is_err());
    }

    #[test]
    fn test_jsonpath_exists_op() {
        assert_eq!(
            rw("SELECT * FROM t WHERE 数据 @? '$.a' AND id = ?"),
            "SELECT * FROM t WHERE 数据 @? '$.a' AND id = $1"
        );
    }

    #[test]
    fn test_triple_qmark() {
        // ?? 先吃掉两个还原成字面 ?，剩下一个是占位符
        assert_eq!(rw("???"), "?$1");
    }

    #[test]
    fn test_double_qmark_not_two_params() {
        // 两个相邻占位符在任何方言里都得有分隔符，所以 ?? 只可能是转义
        assert_eq!(rw("??"), "?");
        assert_eq!(rw("?,?"), "$1,$2");
    }

    // ── 混用与错误 ────────────────────────────────────────

    #[test]
    fn test_mixed_dollar_and_qmark_errors() {
        let err_val = rewrite_to_pg_placeholders("WHERE a = $1 AND b = ?").unwrap_err();
        assert!(err_val.contains("混用"), "{}", err_val);
    }

    #[test]
    fn test_unclosed_string_errors() {
        assert!(rewrite_to_pg_placeholders("SELECT 'abc WHERE id = ?").is_err());
    }

    #[test]
    fn test_unclosed_double_quote_errors() {
        assert!(rewrite_to_pg_placeholders(r#"SELECT "abc WHERE id = ?"#).is_err());
    }

    #[test]
    fn test_unclosed_block_comment_errors() {
        assert!(rewrite_to_pg_placeholders("SELECT /* 注释 WHERE id = ?").is_err());
    }

    #[test]
    fn test_unclosed_dollar_quote_errors() {
        assert!(rewrite_to_pg_placeholders("DO $体$ BEGIN ? END; SELECT ?").is_err());
    }

    // ── 类型转换与综合 ────────────────────────────────────

    #[test]
    fn test_pg_typecast_unaffected() {
        assert_eq!(
            rw("SELECT a::text FROM t WHERE b::int = ? AND c = ?::text"),
            "SELECT a::text FROM t WHERE b::int = $1 AND c = $2::text"
        );
    }

    #[test]
    fn test_combined_scenario() {
        let orig = "-- 取用户卡片 ?\n\
                  SELECT c.\"标?题\", c.数据 @? '$.封面', 'it''s ? ok' AS 备注\n\
                  FROM 卡片 c /* 注释 /* 嵌套 ? */ 仍在注释 */\n\
                  WHERE c.用户id = ? AND c.配置 ?? 'vip' AND c.标签 = ANY(?)\n\
                  ORDER BY c.创建时间 DESC LIMIT ? OFFSET ?";
        let expected = "-- 取用户卡片 ?\n\
                    SELECT c.\"标?题\", c.数据 @? '$.封面', 'it''s ? ok' AS 备注\n\
                    FROM 卡片 c /* 注释 /* 嵌套 ? */ 仍在注释 */\n\
                    WHERE c.用户id = $1 AND c.配置 ? 'vip' AND c.标签 = ANY($2)\n\
                    ORDER BY c.创建时间 DESC LIMIT $3 OFFSET $4";
        let (rewritten, item_count) = rewrite_to_pg_placeholders_counted(orig).unwrap();
        assert_eq!(rewritten, expected);
        assert_eq!(item_count, 4);
    }

    #[test]
    fn test_real_app_queries() {
        // 取自 项目/ 下应用的常见写法
        assert_eq!(
            rw("INSERT INTO 会话 (会话id, 用户id, 过期时间) VALUES (?, ?, ?) ON CONFLICT (会话id) DO UPDATE SET 过期时间 = ?"),
            "INSERT INTO 会话 (会话id, 用户id, 过期时间) VALUES ($1, $2, $3) ON CONFLICT (会话id) DO UPDATE SET 过期时间 = $4"
        );
        assert_eq!(
            rw("DELETE FROM 会话 WHERE 用户id = ?"),
            "DELETE FROM 会话 WHERE 用户id = $1"
        );
        assert_eq!(
            rw("SELECT * FROM 动作 WHERE 部位 LIKE ? ORDER BY id LIMIT ?"),
            "SELECT * FROM 动作 WHERE 部位 LIKE $1 ORDER BY id LIMIT $2"
        );
    }

    #[test]
    fn test_more_than_nine_params() {
        let rewritten = rw(&"?,".repeat(12));
        assert!(rewritten.starts_with("$1,$2,"), "{}", rewritten);
        assert!(rewritten.contains("$10,$11,$12,"), "{}", rewritten);
    }
}
