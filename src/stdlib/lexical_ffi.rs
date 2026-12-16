//! 词法索引 FFI —— 内存态、增量、BM25 top-K 词法检索（与 vindex_ffi 成对，做混合检索）。
//!
//! 向量检索（vindex）擅长语义相近但用词不同的召回；反过来「精确关键词/代号/型号」
//! （如 QX-9000）语义平淡时向量常常漏，词法检索必中。两路各有强弱 → 上层 RRF 融合。
//!
//! 中文没有空格分词，也不想引入分词器依赖：
//!   - CJK（及一切非 ASCII 的字母/数字）用 **单字 + 相邻字符 bigram** 作 term：
//!       "混合检索" → [混, 合, 检, 索, 混合, 合检, 检索]
//!     bigram 提供短语区分度，单字兜底召回，对中文检索足够好且零依赖；
//!   - ASCII 按 空白/标点 切词、小写化："QX-9000" → [qx, 9000]；
//!   - 标点/空白打断 bigram 连续性（"你好，世界" 不产生 "好世"）。
//!
//! BM25 标准公式（k1=1.2, b=0.75），IDF 用 ln(1 + (N-df+0.5)/(df+0.5))（非负）。
//! 结构与 vindex_ffi 一致：全局池按 键 分索引，reset/add/search/size/free；
//! search 返回 JSON 数组 [{"id":..,"score":..}]（按分降序），与 qi_vindex_search 同风格。

#![allow(non_snake_case)]

use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::{Mutex, OnceLock};

const K1: f64 = 1.2;
const B: f64 = 0.75;

/// 一个键对应的 BM25 索引：文档表 + 倒排表（term → [(文档槽位, 词频)]）。
#[derive(Default)]
struct LexIndex {
    /// 每篇：(外部 id, 文档 token 总数)。槽位 = Vec 下标，append-only。
    doc: Vec<(i64, u32)>,
    /// term → 倒排链 [(槽位, tf)]。add 追加即可，无需重建。
    inverted: HashMap<String, Vec<(u32, u32)>>,
    /// 所有文档 token 总数（求平均长度用）。
    total_terms: u64,
}

static INDEX_POOL: OnceLock<Mutex<HashMap<i64, LexIndex>>> = OnceLock::new();

fn get_index_pool() -> &'static Mutex<HashMap<i64, LexIndex>> {
    INDEX_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 切词：CJK 单字 + bigram；ASCII 字母数字连成小写词；其余字符作分隔并打断 bigram。
fn tokenize_text(text: &str) -> Vec<String> {
    let mut vocab = Vec::new();
    let mut ascii_word = String::new();
    let mut prev_char: Option<char> = None;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            // ASCII 词内字符：累积、小写化；同时打断 CJK bigram
            ascii_word.push(c.to_ascii_lowercase());
            prev_char = None;
        } else {
            if !ascii_word.is_empty() {
                vocab.push(std::mem::take(&mut ascii_word));
            }
            if c.is_alphabetic() || c.is_numeric() {
                // 非 ASCII 的字母/数字（中文、全角等）：单字 term
                vocab.push(c.to_string());
                if let Some(p) = prev_char {
                    let mut pair_val = String::with_capacity(8);
                    pair_val.push(p);
                    pair_val.push(c);
                    vocab.push(pair_val);
                }
                prev_char = Some(c);
            } else {
                // 标点/空白：打断 bigram
                prev_char = None;
            }
        }
    }
    if !ascii_word.is_empty() {
        vocab.push(ascii_word);
    }
    vocab
}

/// 纯逻辑加文档（供 FFI 和单测共用）。返回加后文档数。
fn index_add_doc(idx: &mut LexIndex, id: i64, text: &str) -> usize {
    let vocab = tokenize_text(text);
    let slot_idx = idx.doc.len() as u32;
    let mut term_freq: HashMap<String, u32> = HashMap::new();
    for word in &vocab {
        *term_freq.entry(word.clone()).or_insert(0) += 1;
    }
    idx.doc.push((id, vocab.len() as u32));
    idx.total_terms += vocab.len() as u64;
    for (word, tf) in term_freq {
        idx.inverted.entry(word).or_default().push((slot_idx, tf));
    }
    idx.doc.len()
}

/// 纯逻辑 BM25 搜索（供 FFI 和单测共用）。返回 [(id, score)] 按分降序，最多 k 条。
fn index_search(idx: &LexIndex, query: &str, k: usize) -> Vec<(i64, f64)> {
    let n = idx.doc.len();
    if n == 0 {
        return Vec::new();
    }
    let avg_len = idx.total_terms as f64 / n as f64;

    // 查询 term 去重（BM25 对重复查询词不重复计分即可，简单稳妥）
    let mut query_terms = tokenize_text(query);
    query_terms.sort();
    query_terms.dedup();

    let mut score_val: HashMap<u32, f64> = HashMap::new();
    for word in &query_terms {
        let chain = match idx.inverted.get(word) {
            Some(l) => l,
            None => continue,
        };
        let df = chain.len() as f64;
        // 非负 IDF 变体：ln(1 + (N - df + 0.5) / (df + 0.5))
        let idf = (1.0 + (n as f64 - df + 0.5) / (df + 0.5)).ln();
        for (slot_idx, tf) in chain {
            let len_val = idx.doc[*slot_idx as usize].1 as f64;
            let tf = *tf as f64;
            let minute =
                idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * len_val / avg_len.max(1e-9)));
            *score_val.entry(*slot_idx).or_insert(0.0) += minute;
        }
    }

    let mut ranked: Vec<(i64, f64)> = score_val
        .into_iter()
        .map(|(slot_idx, minute)| (idx.doc[slot_idx as usize].0, minute))
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked.truncate(if k > 0 { k } else { ranked.len() });
    ranked
}

fn get_text(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().to_string()
}

/// 清空/新建 键 对应的词法索引。
#[no_mangle]
pub extern "C" fn qi_lexidx_reset(key: i64) -> i64 {
    let mut pool = get_index_pool().lock().unwrap();
    pool.insert(key, LexIndex::default());
    1
}

/// 往 键 索引里加一篇 (id, 文本)。空文本忽略。返回索引当前文档数。
#[no_mangle]
pub extern "C" fn qi_lexidx_add(key: i64, id: i64, text_ptr: *const c_char) -> i64 {
    let text = get_text(text_ptr);
    let mut pool = get_index_pool().lock().unwrap();
    let idx = pool.entry(key).or_default();
    if text.is_empty() {
        return idx.doc.len() as i64;
    }
    index_add_doc(idx, id, &text) as i64
}

/// 在 键 索引里 BM25 搜 top-K，返回 JSON 数组 [{"id":..,"score":..}]（按分降序）。
/// 无命中/索引不存在 → "[]"。
#[no_mangle]
pub extern "C" fn qi_lexidx_search(key: i64, query_ptr: *const c_char, k: i64) -> *mut c_char {
    let query = get_text(query_ptr);
    let empty = || crate::stdlib::qi_str::rc_cstr_from_string("[]".to_string());
    if query.is_empty() {
        return empty();
    }
    let pool = get_index_pool().lock().unwrap();
    let idx = match pool.get(&key) {
        Some(s) => s,
        None => return empty(),
    };
    let ranked = index_search(idx, &query, if k > 0 { k as usize } else { usize::MAX });
    let res_val: Vec<Value> = ranked
        .iter()
        .map(|(id, minute)| json!({"id": id, "score": minute}))
        .collect();
    crate::stdlib::qi_str::rc_cstr_from_string(Value::Array(res_val).to_string())
}

/// 键 索引文档数。
#[no_mangle]
pub extern "C" fn qi_lexidx_size(key: i64) -> i64 {
    let pool = get_index_pool().lock().unwrap();
    pool.get(&key).map(|s| s.doc.len() as i64).unwrap_or(0)
}

/// 释放 键 索引。
#[no_mangle]
pub extern "C" fn qi_lexidx_free(key: i64) -> i64 {
    let mut pool = get_index_pool().lock().unwrap();
    pool.remove(&key);
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cjk_bigram_split() {
        let vocab = tokenize_text("混合检索");
        assert_eq!(vocab, vec!["混", "合", "混合", "检", "合检", "索", "检索"]);
    }

    #[test]
    fn test_punct_breaks_bigram() {
        let vocab = tokenize_text("你好，世界");
        // 不应出现跨标点的 "好世"
        assert!(!vocab.iter().any(|t| t == "好世"));
        assert!(vocab.iter().any(|t| t == "你好"));
        assert!(vocab.iter().any(|t| t == "世界"));
    }

    #[test]
    fn test_ascii_punct_split_lower() {
        let vocab = tokenize_text("Hello, QX-9000 World!");
        assert_eq!(vocab, vec!["hello", "qx", "9000", "world"]);
    }

    #[test]
    fn test_mixed_cjk_ascii() {
        let vocab = tokenize_text("产品QX-9000量产");
        // ASCII 词与中文单字/bigram 共存，且 ASCII 打断中文 bigram（无 "品量"）
        assert!(vocab.contains(&"qx".to_string()));
        assert!(vocab.contains(&"9000".to_string()));
        assert!(vocab.contains(&"产品".to_string()));
        assert!(vocab.contains(&"量产".to_string()));
        assert!(!vocab.contains(&"品量".to_string()));
    }

    #[test]
    fn test_bm25_more_terms_higher_score() {
        let mut idx = LexIndex::default();
        index_add_doc(&mut idx, 1, "混合检索 结合 混合检索 的两路召回"); // 查询词出现两次
        index_add_doc(
            &mut idx,
            2,
            "混合检索 是一种方法，另外还有别的很多方法可以选",
        );
        index_add_doc(&mut idx, 3, "今天天气很好，出去散步");
        let ranked = index_search(&idx, "混合检索", 10);
        assert_eq!(ranked.len(), 2, "无关文档不应命中: {:?}", ranked);
        assert_eq!(
            ranked[0].0, 1,
            "查询词出现更多、文档更短者应排前: {:?}",
            ranked
        );
        assert_eq!(ranked[1].0, 2);
        assert!(ranked[0].1 > ranked[1].1);
    }

    #[test]
    fn test_bm25_exact_code_matches() {
        let mut idx = LexIndex::default();
        index_add_doc(&mut idx, 1, "产品代号 QX-9000 已进入量产阶段");
        index_add_doc(&mut idx, 2, "把热点数据放进缓存能减少数据库压力");
        let ranked = index_search(&idx, "QX-9000 进度如何", 5);
        assert!(!ranked.is_empty());
        assert_eq!(ranked[0].0, 1);
    }

    #[test]
    fn test_empty_index_and_query_safe() {
        let idx = LexIndex::default();
        assert!(index_search(&idx, "任意", 5).is_empty());
        let mut idx2 = LexIndex::default();
        index_add_doc(&mut idx2, 1, "内容");
        assert!(index_search(&idx2, "", 5).is_empty());
    }

    #[test]
    fn test_ffi_roundtrip() {
        use std::ffi::CString;
        let key = 987_654_321;
        qi_lexidx_reset(key);
        let doc1 = CString::new("数据库连接池优化吞吐").unwrap();
        let doc2 = CString::new("食堂新增川菜窗口").unwrap();
        assert_eq!(qi_lexidx_add(key, 11, doc1.as_ptr()), 1);
        assert_eq!(qi_lexidx_add(key, 22, doc2.as_ptr()), 2);
        assert_eq!(qi_lexidx_size(key), 2);
        let query_str = CString::new("连接池").unwrap();
        let reply = qi_lexidx_search(key, query_str.as_ptr(), 3);
        let reply_text = unsafe { CStr::from_ptr(reply) }
            .to_string_lossy()
            .to_string();
        let v: Value = serde_json::from_str(&reply_text).unwrap();
        assert_eq!(v[0]["id"].as_i64(), Some(11));
        qi_lexidx_free(key);
        assert_eq!(qi_lexidx_size(key), 0);
    }
}
