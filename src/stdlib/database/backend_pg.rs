// PostgreSQL 后端（同步 `postgres` crate）。
//
// 整份文件被 database_ffi.rs 里 `#[cfg(feature = "db-postgres")] include!` 进来，
// 所以内部不再逐项加 cfg。

use bytes::BytesMut;
use postgres::types::{Format, FromSql, IsNull, ToSql, Type};
use postgres::{Client, NoTls, Row};

/// 一条 PG 连接。
///
/// `事务中` 自己记而不是问 ConnectionState：取 `lastval()` 时要不要套 SAVEPOINT
/// 只跟连接自身的事务状态有关，让后端自洽比跨层传参可靠。
struct PgConn {
    client: Client,
    in_tx: bool,
    last_insert: i64,
}

fn to_pg_err(err: postgres::Error) -> DbError {
    DbError::new(err.to_string())
}

impl PgConn {
    fn open(conn_str: &str) -> Result<PgConn, DbError> {
        // NoTls：S1 只解决「能连」。要 TLS 时走 qi-runtime 的 tls_client（设计文档第七节）。
        let client = Client::connect(conn_str, NoTls).map_err(to_pg_err)?;
        Ok(PgConn {
            client,
            in_tx: false,
            last_insert: 0,
        })
    }

    fn exec(&mut self, sql: &str) -> Result<usize, DbError> {
        match self.client.execute(sql, &[]) {
            Ok(row_count) => {
                if is_insert_stmt(sql) {
                    self.last_insert = self.read_lastval();
                }
                Ok(row_count as usize)
            }
            Err(err) => {
                // PG 的扩展查询协议一次只收一条语句，而建表脚本常是分号连写的多条。
                // 这种情况 prepare 阶段就失败了、一条都没执行，重试 batch_execute 是安全的。
                if err.to_string().contains("cannot insert multiple commands") {
                    self.client.batch_execute(sql).map_err(to_pg_err)?;
                    Ok(0)
                } else {
                    Err(to_pg_err(err))
                }
            }
        }
    }

    fn exec_params(&mut self, sql: &str, params: &[ParamValue]) -> Result<(usize, i64), DbError> {
        let stmt = rewrite_pg_placeholders(sql, params.len())?;
        let bound_val: Vec<PgParam<'_>> = params.iter().map(PgParam).collect();
        let ref_val: Vec<&(dyn ToSql + Sync)> =
            bound_val.iter().map(|val| val as &(dyn ToSql + Sync)).collect();
        let row_count = self
            .client
            .execute(stmt.as_str(), &ref_val)
            .map_err(to_pg_err)? as usize;
        // 只在 INSERT 后取，别的语句取了也只是上一次的陈值，还白费一次往返。
        if is_insert_stmt(&stmt) {
            self.last_insert = self.read_lastval();
        }
        Ok((row_count, self.last_insert))
    }

    fn query(&mut self, sql: &str, params: &[ParamValue]) -> Result<String, DbError> {
        let stmt = rewrite_pg_placeholders(sql, params.len())?;
        let bound_val: Vec<PgParam<'_>> = params.iter().map(PgParam).collect();
        let ref_val: Vec<&(dyn ToSql + Sync)> =
            bound_val.iter().map(|val| val as &(dyn ToSql + Sync)).collect();
        let rows = self.client.query(stmt.as_str(), &ref_val).map_err(to_pg_err)?;
        let result: Vec<JsonValue> = rows.iter().map(pg_row_to_json).collect();
        Ok(JsonValue::Array(result).to_string())
    }

    fn run_tx(&mut self, action: TxAction) -> Result<(), DbError> {
        // PG 没有 SQLite 的 BEGIN IMMEDIATE —— 它靠行锁，不需要提前占写锁。
        let sql = match action {
            TxAction::Begin | TxAction::BeginExclusive => "BEGIN",
            TxAction::Commit => "COMMIT",
            TxAction::Rollback => "ROLLBACK",
        };
        self.client.batch_execute(sql).map_err(to_pg_err)?;
        self.in_tx = matches!(action, TxAction::Begin | TxAction::BeginExclusive);
        Ok(())
    }

    fn last_insert_id(&mut self) -> i64 {
        self.last_insert
    }

    /// 空的 simple_query 就是一次完整往返，但不产生任何服务端工作 ——
    /// rust-postgres 官方的池适配器（r2d2_postgres）也是这么探活的。
    fn ping(&mut self) -> Result<(), DbError> {
        self.client.simple_query("").map(|_| ()).map_err(to_pg_err)
    }

    fn is_broken(&mut self) -> bool {
        self.client.is_closed()
    }

    /// PG 没有 `last_insert_rowid()`。`lastval()` 返回本会话最近一次 `nextval()`
    /// 的结果，插入自增主键后正是新 id —— 语义与 MySQL 的 `LAST_INSERT_ID()` 一致。
    ///
    /// 坑：本会话还没用过序列时 `lastval()` 会报错，而 PG 里事务中的任何错误都会把
    /// 整个事务打成 aborted。所以事务内必须用 SAVEPOINT 兜住这次试探。
    fn read_lastval(&mut self) -> i64 {
        if !self.in_tx {
            return self
                .client
                .query_one("SELECT lastval()", &[])
                .ok()
                .and_then(|row| row.try_get::<_, i64>(0).ok())
                .unwrap_or(0);
        }
        if self.client.batch_execute("SAVEPOINT _qi_lastval").is_err() {
            return 0;
        }
        match self.client.query_one("SELECT lastval()", &[]) {
            Ok(row) => {
                let _ = self.client.batch_execute("RELEASE SAVEPOINT _qi_lastval");
                row.try_get::<_, i64>(0).unwrap_or(0)
            }
            Err(_) => {
                let _ = self
                    .client
                    .batch_execute("ROLLBACK TO SAVEPOINT _qi_lastval");
                0
            }
        }
    }
}

fn is_insert_stmt(sql: &str) -> bool {
    sql.trim_start()
        .get(..6)
        .is_some_and(|head| head.eq_ignore_ascii_case("insert"))
}

/// `?` → `$n`。没有参数就没有占位符可改：此时 SQL 里的 `?` 只可能是 jsonb 运算符，
/// 一律不动，免得改坏（设计文档八节风险表：改写宁可不猜）。
fn rewrite_pg_placeholders(sql: &str, param_count: usize) -> Result<String, DbError> {
    if param_count == 0 {
        return Ok(sql.to_string());
    }
    super::sql_dialect::rewrite_to_pg_placeholders(sql).map_err(DbError::new)
}

// ── 参数绑定 ────────────────────────────────────────────────────────────────

/// 参数一律以**文本格式**发出去。
///
/// 二进制格式要求 Rust 类型和列类型严格对上（i64 绑到 int4 列会被 rust-postgres
/// 直接拒掉），而我们的窄腰只有 5 种类型、根本不知道列是 int2 还是 numeric 还是
/// timestamptz。文本格式把解析交给 PG 自己 —— 这也正是 libpq/PDO 的做法。
#[derive(Debug)]
struct PgParam<'a>(&'a ParamValue);

impl ToSql for PgParam<'_> {
    fn to_sql(
        &self,
        _kind: &Type,
        output: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        let text = match self.0 {
            ParamValue::Null => return Ok(IsNull::Yes),
            ParamValue::Bool(val) => (if *val { "true" } else { "false" }).to_string(),
            ParamValue::Int(val) => val.to_string(),
            ParamValue::Float(val) => val.to_string(),
            ParamValue::Text(val) => val.clone(),
        };
        output.extend_from_slice(text.as_bytes());
        Ok(IsNull::No)
    }

    fn accepts(_kind: &Type) -> bool {
        true
    }

    fn to_sql_checked(
        &self,
        kind: &Type,
        output: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        self.to_sql(kind, output)
    }

    fn encode_format(&self, _kind: &Type) -> Format {
        Format::Text
    }
}

// ── 结果解码 ────────────────────────────────────────────────────────────────

/// 拿列的原始字节。rust-postgres 固定用二进制结果格式，而我们要按设计文档 4.2 节
/// 自己决定降级方式（尤其 numeric 必须转字符串），所以绕过它的 FromSql 实现，
/// 只把裸字节要出来。
struct PgRawValue(Option<Vec<u8>>);

impl FromSql<'_> for PgRawValue {
    fn from_sql(
        _kind: &Type,
        raw: &[u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(PgRawValue(Some(raw.to_vec())))
    }

    fn from_sql_null(_kind: &Type) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(PgRawValue(None))
    }

    fn accepts(_kind: &Type) -> bool {
        true
    }
}

fn pg_row_to_json(row: &Row) -> JsonValue {
    let mut obj = serde_json::Map::new();
    for (seq, col) in row.columns().iter().enumerate() {
        let val = match row.try_get::<_, PgRawValue>(seq) {
            Ok(PgRawValue(Some(raw))) => decode_pg_val(col.type_(), &raw),
            _ => JsonValue::Null,
        };
        obj.insert(col.name().to_string(), val);
    }
    JsonValue::Object(obj)
}

fn read_i16(raw: &[u8]) -> i64 {
    let mut bytes = [0u8; 2];
    let len_val = 2.min(raw.len());
    bytes[..len_val].copy_from_slice(&raw[..len_val]);
    i64::from(i16::from_be_bytes(bytes))
}

fn read_i32(raw: &[u8]) -> i64 {
    let mut bytes = [0u8; 4];
    bytes[..4.min(raw.len())].copy_from_slice(&raw[..4.min(raw.len())]);
    i64::from(i32::from_be_bytes(bytes))
}

fn read_i64(raw: &[u8]) -> i64 {
    let mut bytes = [0u8; 8];
    bytes[..8.min(raw.len())].copy_from_slice(&raw[..8.min(raw.len())]);
    i64::from_be_bytes(bytes)
}

fn lossy_text(raw: &[u8]) -> JsonValue {
    // 设计文档 4.2：其余一切转字符串，转不动则 null。
    match std::str::from_utf8(raw) {
        Ok(text) => JsonValue::String(text.to_string()),
        Err(_) => JsonValue::Null,
    }
}

fn decode_pg_val(kind: &Type, raw: &[u8]) -> JsonValue {
    if *kind == Type::BOOL {
        return json!(raw.first().copied().unwrap_or(0) != 0);
    }
    if *kind == Type::INT2 {
        return json!(read_i16(raw));
    }
    if *kind == Type::INT4 || *kind == Type::OID {
        return json!(read_i32(raw));
    }
    if *kind == Type::INT8 {
        return json!(read_i64(raw));
    }
    if *kind == Type::FLOAT4 {
        return json!(f64::from(f32::from_bits(read_i32(raw) as u32)));
    }
    if *kind == Type::FLOAT8 {
        return json!(f64::from_bits(read_i64(raw) as u64));
    }
    if *kind == Type::NUMERIC {
        // 金额靠它。JSON number 是 f64，会丢精度 —— 必须字符串。
        return decode_numeric(raw).map_or(JsonValue::Null, JsonValue::String);
    }
    if *kind == Type::TEXT
        || *kind == Type::VARCHAR
        || *kind == Type::BPCHAR
        || *kind == Type::NAME
        || *kind == Type::CHAR
        || *kind == Type::UNKNOWN
    {
        return lossy_text(raw);
    }
    if *kind == Type::UUID {
        return decode_uuid(raw);
    }
    if *kind == Type::JSON {
        return decode_json(raw);
    }
    if *kind == Type::JSONB {
        // jsonb 二进制首字节是格式版本号（目前恒为 1），后面才是 JSON 文本。
        return raw
            .split_first()
            .map_or(JsonValue::Null, |(_, body_str)| decode_json(body_str));
    }
    if *kind == Type::BYTEA {
        return JsonValue::String(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            raw,
        ));
    }
    if *kind == Type::DATE {
        return epoch_date(read_i32(raw)).map_or(JsonValue::Null, |date_val| {
            json!(date_val.format("%Y-%m-%d").to_string())
        });
    }
    if *kind == Type::TIMESTAMP {
        return epoch_timestamp(read_i64(raw)).map_or(JsonValue::Null, |instant_val| {
            json!(instant_val.format("%Y-%m-%d %H:%M:%S%.f").to_string())
        });
    }
    if *kind == Type::TIMESTAMPTZ {
        // 带时区的一律以 UTC 的 RFC3339 呈现，免得两端各自猜本地时区。
        return epoch_timestamp(read_i64(raw))
            .map_or(JsonValue::Null, |instant_val| json!(instant_val.and_utc().to_rfc3339()));
    }
    if *kind == Type::TIME {
        let micros = read_i64(raw);
        return json!(format!(
            "{:02}:{:02}:{:02}{}",
            micros / 3_600_000_000,
            micros / 60_000_000 % 60,
            micros / 1_000_000 % 60,
            if micros % 1_000_000 == 0 {
                String::new()
            } else {
                format!(".{:06}", micros % 1_000_000)
            }
        ));
    }
    lossy_text(raw)
}

fn decode_json(raw: &[u8]) -> JsonValue {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(JsonValue::Null)
}

fn decode_uuid(raw: &[u8]) -> JsonValue {
    if raw.len() != 16 {
        return JsonValue::Null;
    }
    let to_hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    JsonValue::String(format!(
        "{}-{}-{}-{}-{}",
        &to_hex[0..8],
        &to_hex[8..12],
        &to_hex[12..16],
        &to_hex[16..20],
        &to_hex[20..32]
    ))
}

/// PG 的日期/时间戳纪元是 2000-01-01，不是 Unix 纪元。
fn pg_epoch() -> chrono::NaiveDateTime {
    chrono::NaiveDate::from_ymd_opt(2000, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
}

fn epoch_date(days: i64) -> Option<chrono::NaiveDate> {
    pg_epoch()
        .date()
        .checked_add_signed(chrono::Duration::days(days))
}

fn epoch_timestamp(micros: i64) -> Option<chrono::NaiveDateTime> {
    pg_epoch().checked_add_signed(chrono::Duration::microseconds(micros))
}

/// numeric 的二进制布局：ndigits / weight / sign / dscale 四个 i16，
/// 后面跟 ndigits 个 base-10000 的数字组，值 = Σ digits[i] × 10000^(weight-i)。
/// 手写解码是为了拿到**精确十进制字符串**（不引 rust_decimal —— 它上限 28 位，
/// 而 PG numeric 可以更长）。
fn decode_numeric(raw: &[u8]) -> Option<String> {
    if raw.len() < 8 {
        return None;
    }
    let group_count = i16::from_be_bytes([raw[0], raw[1]]) as i32;
    let weight = i16::from_be_bytes([raw[2], raw[3]]) as i32;
    let sign = u16::from_be_bytes([raw[4], raw[5]]);
    let frac_digits = u16::from_be_bytes([raw[6], raw[7]]) as usize;
    if sign == 0xC000 {
        return Some("NaN".to_string());
    }
    if raw.len() < 8 + group_count as usize * 2 {
        return None;
    }
    let group = |seq: i32| -> i32 {
        if seq < 0 || seq >= group_count {
            return 0;
        }
        let offset = 8 + seq as usize * 2;
        i16::from_be_bytes([raw[offset], raw[offset + 1]]) as i32
    };

    let mut result = String::new();
    if sign == 0x4000 {
        result.push('-');
    }
    if weight < 0 {
        result.push('0');
    } else {
        for seq in 0..=weight {
            if seq == 0 {
                result.push_str(&group(seq).to_string());
            } else {
                result.push_str(&format!("{:04}", group(seq)));
            }
        }
    }
    if frac_digits > 0 {
        let mut frac = String::new();
        let mut seq = weight + 1;
        while frac.len() < frac_digits {
            frac.push_str(&format!("{:04}", group(seq)));
            seq += 1;
        }
        frac.truncate(frac_digits);
        result.push('.');
        result.push_str(&frac);
    }
    Some(result)
}
