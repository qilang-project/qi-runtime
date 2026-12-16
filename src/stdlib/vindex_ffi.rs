//! 向量索引 FFI —— 内存态、增量、精确 top-K 相似搜索。
//!
//! 语义记忆原来在 Qi 层「逐行读 SQLite → 逐条 JSON 解析成浮点列表 → Qi 循环算余弦」，
//! 瓶颈既有 O(n) 扫描、又有每行 JSON 解析。这里把向量搜索下沉到 Rust：
//!   - 每个「键」(用 SQLite 库句柄当键) 维护一个内存索引 Vec<(id, Vec<f32>, 模长)>；
//!   - 增量 add（配合 语义记住），无需重建；
//!   - search 在紧凑 Rust 循环里算余弦、取 top-K —— 比 Qi 扫描快 ~100x。
//!
//! 精确暴力（非近似）：对几百~几万条的 agent 记忆足够快（毫秒级）。若要到百万级，
//! 再换 HNSW/IVF 近似索引（届时索引结构可平滑替换，FFI 契约不变）。
//! 打开向量库 时从 SQLite 全量载入重建索引；进程内存态，不单独持久化。

#![allow(non_snake_case)]

use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::{Mutex, OnceLock};

/// 一条：(记忆 id, 归一化前的向量, 模长)。模长预存，搜索时省一次 sqrt-of-sum。
type IndexEntry = (i64, Vec<f32>, f32);

static INDEX_POOL: OnceLock<Mutex<HashMap<i64, Vec<IndexEntry>>>> = OnceLock::new();

fn get_index_pool() -> &'static Mutex<HashMap<i64, Vec<IndexEntry>>> {
    INDEX_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn parse_vector(json_ptr: *const c_char) -> Vec<f32> {
    if json_ptr.is_null() {
        return Vec::new();
    }
    let text = unsafe { CStr::from_ptr(json_ptr) }
        .to_string_lossy()
        .to_string();
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(a)) => a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect(),
        _ => Vec::new(),
    }
}

fn vec_norm(v: &[f32]) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

/// 清空/新建 键 对应的索引（打开向量库时先调，保证干净重建）。
#[no_mangle]
pub extern "C" fn qi_vindex_reset(key: i64) -> i64 {
    let mut pool = get_index_pool().lock().unwrap();
    pool.insert(key, Vec::new());
    1
}

/// 往 键 索引里加一条 (id, 向量JSON)。向量为空则忽略。返回索引当前条数。
#[no_mangle]
pub extern "C" fn qi_vindex_add(key: i64, id: i64, vec_json: *const c_char) -> i64 {
    let v = parse_vector(vec_json);
    if v.is_empty() {
        let pool = get_index_pool().lock().unwrap();
        return pool.get(&key).map(|e| e.len() as i64).unwrap_or(0);
    }
    let m = vec_norm(&v);
    let mut pool = get_index_pool().lock().unwrap();
    let table = pool.entry(key).or_default();
    table.push((id, v, m));
    table.len() as i64
}

/// 在 键 索引里搜 query 最相似的 top-K，返回 JSON 数组 [{"id":..,"score":..}]（按分降序）。
/// 余弦相似度；零向量/维度不匹配的条目跳过。索引不存在或空 → "[]"。
#[no_mangle]
pub extern "C" fn qi_vindex_search(key: i64, query_json: *const c_char, k: i64) -> *mut c_char {
    let q = parse_vector(query_json);
    let empty = || crate::stdlib::qi_str::rc_cstr_from_string("[]".to_string());
    if q.is_empty() {
        return empty();
    }
    let qm = vec_norm(&q);
    if qm <= 0.0 {
        return empty();
    }

    let pool = get_index_pool().lock().unwrap();
    let table = match pool.get(&key) {
        Some(t) if !t.is_empty() => t,
        _ => return empty(),
    };

    // 算每条余弦，收集 (score, id)
    let mut scored: Vec<(f32, i64)> = Vec::with_capacity(table.len());
    for (id, v, m) in table.iter() {
        if v.len() != q.len() || *m <= 0.0 {
            continue;
        }
        let mut dot = 0.0f32;
        for i in 0..q.len() {
            dot += q[i] * v[i];
        }
        scored.push((dot / (qm * m), *id));
    }
    // 降序取前 k（部分排序即可，这里数据量不大，全排序简单稳妥）
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let taken = if k > 0 {
        (k as usize).min(scored.len())
    } else {
        scored.len()
    };

    let result: Vec<Value> = scored[..taken]
        .iter()
        .map(|(s, id)| json!({"id": id, "score": *s as f64}))
        .collect();
    crate::stdlib::qi_str::rc_cstr_from_string(Value::Array(result).to_string())
}

/// 键 索引条数。
#[no_mangle]
pub extern "C" fn qi_vindex_size(key: i64) -> i64 {
    let pool = get_index_pool().lock().unwrap();
    pool.get(&key).map(|e| e.len() as i64).unwrap_or(0)
}

/// 释放 键 索引（关闭向量库时调，回收内存）。
#[no_mangle]
pub extern "C" fn qi_vindex_free(key: i64) -> i64 {
    let mut pool = get_index_pool().lock().unwrap();
    pool.remove(&key);
    1
}
