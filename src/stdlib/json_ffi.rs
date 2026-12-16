//! JSON数据处理FFI模块 (JSON Data Processing FFI Module)
//!
//! 提供JSON对象和数组的创建、操作和序列化功能
//! Provides JSON object and array creation, manipulation, and serialization

use serde_json::{Map, Number, Value};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

// JSON值存储
static JSON_VALUES: Mutex<Option<HashMap<u64, Value>>> = Mutex::new(None);
// 句柄计数器：必须原子 —— 真并发下多 goroutine 同时建 JSON，`static mut u64`
// 竞态自增会发出重复句柄，两个「不同」对象别名同一 HashMap 项，并发改动 → 堆损坏。
static NEXT_JSON_ID: AtomicU64 = AtomicU64::new(1);

/// 初始化JSON存储
fn init_json_storage() {
    let mut storage = JSON_VALUES.lock().unwrap();
    if storage.is_none() {
        *storage = Some(HashMap::new());
    }
}

/// 句柄池里还活着的 JSON 值个数（给 进程统计 用：涨不停 = 有人忘了 删除）
pub fn live_handle_count() -> i64 {
    JSON_VALUES
        .lock()
        .map(|s| s.as_ref().map(|m| m.len() as i64).unwrap_or(0))
        .unwrap_or(0)
}

/// 获取下一个JSON ID（原子，真并发安全）
fn next_json_id() -> u64 {
    NEXT_JSON_ID.fetch_add(1, Ordering::Relaxed)
}

// ============================================================================
// JSON对象和数组创建 (JSON Object and Array Creation)
// ============================================================================

/// 创建JSON对象
#[no_mangle]
pub extern "C" fn qi_json_create_object() -> i64 {
    init_json_storage();
    let id = next_json_id();

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        map.insert(id, Value::Object(Map::new()));
    }

    id as i64
}

/// 创建JSON数组
#[no_mangle]
pub extern "C" fn qi_json_create_array() -> i64 {
    init_json_storage();
    let id = next_json_id();

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        map.insert(id, Value::Array(Vec::new()));
    }

    id as i64
}

// ============================================================================
// JSON对象字段设置 (JSON Object Field Setting)
// ============================================================================

/// 设置字符串字段
#[no_mangle]
pub extern "C" fn qi_json_set_string(obj_id: i64, key: *const c_char, value: *const c_char) -> i64 {
    if obj_id <= 0 || key.is_null() || value.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return 0,
        }
    };

    let value_str = unsafe {
        match CStr::from_ptr(value).to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return 0,
        }
    };

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if let Some(Value::Object(ref mut obj)) = map.get_mut(&(obj_id as u64)) {
            obj.insert(key_str, Value::String(value_str));
            return 1;
        }
    }
    0
}

/// 设置整数字段
#[no_mangle]
pub extern "C" fn qi_json_set_int(obj_id: i64, key: *const c_char, value: i64) -> i64 {
    if obj_id <= 0 || key.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return 0,
        }
    };

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if let Some(Value::Object(ref mut obj)) = map.get_mut(&(obj_id as u64)) {
            obj.insert(key_str, Value::Number(Number::from(value)));
            return 1;
        }
    }
    0
}

/// 设置浮点数字段
#[no_mangle]
pub extern "C" fn qi_json_set_float(obj_id: i64, key: *const c_char, value: f64) -> i64 {
    if obj_id <= 0 || key.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return 0,
        }
    };

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if let Some(Value::Object(ref mut obj)) = map.get_mut(&(obj_id as u64)) {
            if let Some(num) = Number::from_f64(value) {
                obj.insert(key_str, Value::Number(num));
                return 1;
            }
        }
    }
    0
}

/// 设置布尔字段
#[no_mangle]
pub extern "C" fn qi_json_set_bool(obj_id: i64, key: *const c_char, value: i64) -> i64 {
    if obj_id <= 0 || key.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return 0,
        }
    };

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if let Some(Value::Object(ref mut obj)) = map.get_mut(&(obj_id as u64)) {
            obj.insert(key_str, Value::Bool(value != 0));
            return 1;
        }
    }
    0
}

/// 设置对象字段
#[no_mangle]
pub extern "C" fn qi_json_set_object(obj_id: i64, key: *const c_char, sub_obj_id: i64) -> i64 {
    if obj_id <= 0 || key.is_null() || sub_obj_id <= 0 {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return 0,
        }
    };

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        // 获取子对象的克隆
        if let Some(sub_obj) = map.get(&(sub_obj_id as u64)).cloned() {
            if let Some(Value::Object(ref mut obj)) = map.get_mut(&(obj_id as u64)) {
                obj.insert(key_str, sub_obj);
                return 1;
            }
        }
    }
    0
}

/// 设置数组字段
#[no_mangle]
pub extern "C" fn qi_json_set_array(obj_id: i64, key: *const c_char, array_id: i64) -> i64 {
    if obj_id <= 0 || key.is_null() || array_id <= 0 {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return 0,
        }
    };

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        // 获取数组的克隆
        if let Some(array) = map.get(&(array_id as u64)).cloned() {
            if let Some(Value::Object(ref mut obj)) = map.get_mut(&(obj_id as u64)) {
                obj.insert(key_str, array);
                return 1;
            }
        }
    }
    0
}

// ============================================================================
// JSON对象字段获取 (JSON Object Field Getting)
// ============================================================================

/// 获取字符串字段
#[no_mangle]
pub extern "C" fn qi_json_get_string(obj_id: i64, key: *const c_char) -> *mut c_char {
    // 缺键/无效句柄/非字符串一律返回**空 RC 串**（不是 null）：字符串在 Qi 里永不该为
    // null，返 null 会让下游拼接/打印静默崩坏（询问 遇非法 JSON 就踩过）。空串是安全哨兵。
    let empty = || crate::stdlib::qi_str::rc_cstr_from_str("");
    if obj_id <= 0 || key.is_null() {
        return empty();
    }
    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s,
            Err(_) => return empty(),
        }
    };
    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
            if let Some(Value::String(ref s)) = obj.get(key_str) {
                return crate::stdlib::qi_str::rc_cstr_from_str(s);
            }
        }
    }
    empty()
}

/// 获取整数字段
#[no_mangle]
pub extern "C" fn qi_json_get_int(obj_id: i64, key: *const c_char) -> i64 {
    if obj_id <= 0 || key.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s,
            Err(_) => return 0,
        }
    };

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
            if let Some(Value::Number(ref n)) = obj.get(key_str) {
                // 容错：整数字段收到浮点（LLM 常给 8.5 这类值）→ 截断而非归 0
                return n
                    .as_i64()
                    .or_else(|| n.as_f64().map(|f| f as i64))
                    .unwrap_or(0);
            }
        }
    }
    0
}

/// 获取浮点数字段
#[no_mangle]
pub extern "C" fn qi_json_get_float(obj_id: i64, key: *const c_char) -> f64 {
    if obj_id <= 0 || key.is_null() {
        return 0.0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s,
            Err(_) => return 0.0,
        }
    };

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
            if let Some(Value::Number(ref n)) = obj.get(key_str) {
                return n.as_f64().unwrap_or(0.0);
            }
        }
    }
    0.0
}

/// 获取布尔字段
#[no_mangle]
pub extern "C" fn qi_json_get_bool(obj_id: i64, key: *const c_char) -> i64 {
    if obj_id <= 0 || key.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s,
            Err(_) => return 0,
        }
    };

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
            if let Some(Value::Bool(b)) = obj.get(key_str) {
                return if *b { 1 } else { 0 };
            }
        }
    }
    0
}

/// 获取对象字段
#[no_mangle]
pub extern "C" fn qi_json_get_object(obj_id: i64, key: *const c_char) -> i64 {
    if obj_id <= 0 || key.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s,
            Err(_) => return 0,
        }
    };

    // 先获取对象的克隆
    let cloned_obj = {
        let storage = JSON_VALUES.lock().unwrap();
        if let Some(ref map) = *storage {
            if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
                if let Some(sub_obj) = obj.get(key_str) {
                    if sub_obj.is_object() {
                        Some(sub_obj.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };

    // 如果成功获取，创建新ID并存储
    if let Some(obj) = cloned_obj {
        let new_id = next_json_id();
        let mut storage = JSON_VALUES.lock().unwrap();
        if let Some(ref mut map) = *storage {
            map.insert(new_id, obj);
            return new_id as i64;
        }
    }
    0
}

/// 获取数组字段
#[no_mangle]
pub extern "C" fn qi_json_get_array(obj_id: i64, key: *const c_char) -> i64 {
    if obj_id <= 0 || key.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s,
            Err(_) => return 0,
        }
    };

    // 先获取数组的克隆
    let cloned_array = {
        let storage = JSON_VALUES.lock().unwrap();
        if let Some(ref map) = *storage {
            if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
                if let Some(array) = obj.get(key_str) {
                    if array.is_array() {
                        Some(array.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };

    // 如果成功获取，创建新ID并存储
    if let Some(array) = cloned_array {
        let new_id = next_json_id();
        let mut storage = JSON_VALUES.lock().unwrap();
        if let Some(ref mut map) = *storage {
            map.insert(new_id, array);
            return new_id as i64;
        }
    }
    0
}

/// 取数组里下标为 index 的**数组**元素，返回新句柄（需 qi_json_free）。
///
/// 补一个真实的缺口：对象上有 获取数组，数组元素里却只有 array_get_object，
/// 而它 `is_object()` 一卡，嵌套数组（[[…],[…]]，比如「每项槽位数组的数组」）
/// 根本读不出来 —— 只能退回把子数组序列化成字符串再塞进去，两边都难看。
#[no_mangle]
pub extern "C" fn qi_json_array_get_array(array_id: i64, index: i64) -> i64 {
    if array_id <= 0 || index < 0 {
        return 0;
    }

    let cloned = {
        let storage = JSON_VALUES.lock().unwrap();
        match *storage {
            Some(ref map) => match map.get(&(array_id as u64)) {
                Some(Value::Array(array)) => match array.get(index as usize) {
                    Some(inner) if inner.is_array() => Some(inner.clone()),
                    _ => None,
                },
                _ => None,
            },
            None => None,
        }
    };

    if let Some(inner) = cloned {
        let new_id = next_json_id();
        let mut storage = JSON_VALUES.lock().unwrap();
        if let Some(ref mut map) = *storage {
            map.insert(new_id, inner);
            return new_id as i64;
        }
    }
    0
}

// ============================================================================
// JSON数组操作 (JSON Array Operations)
// ============================================================================

/// 向数组添加字符串
#[no_mangle]
pub extern "C" fn qi_json_array_push_string(array_id: i64, value: *const c_char) -> i64 {
    if array_id <= 0 || value.is_null() {
        return 0;
    }

    let value_str = unsafe {
        match CStr::from_ptr(value).to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return 0,
        }
    };

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if let Some(Value::Array(ref mut array)) = map.get_mut(&(array_id as u64)) {
            array.push(Value::String(value_str));
            return 1;
        }
    }
    0
}

/// 向数组添加整数
#[no_mangle]
pub extern "C" fn qi_json_array_push_int(array_id: i64, value: i64) -> i64 {
    if array_id <= 0 {
        return 0;
    }

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if let Some(Value::Array(ref mut array)) = map.get_mut(&(array_id as u64)) {
            array.push(Value::Number(Number::from(value)));
            return 1;
        }
    }
    0
}

/// 向数组添加浮点数
#[no_mangle]
pub extern "C" fn qi_json_array_push_float(array_id: i64, value: f64) -> i64 {
    if array_id <= 0 {
        return 0;
    }

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if let Some(Value::Array(ref mut array)) = map.get_mut(&(array_id as u64)) {
            if let Some(num) = Number::from_f64(value) {
                array.push(Value::Number(num));
                return 1;
            }
        }
    }
    0
}

/// 向数组添加布尔
#[no_mangle]
pub extern "C" fn qi_json_array_push_bool(array_id: i64, value: i64) -> i64 {
    if array_id <= 0 {
        return 0;
    }

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if let Some(Value::Array(ref mut array)) = map.get_mut(&(array_id as u64)) {
            array.push(Value::Bool(value != 0));
            return 1;
        }
    }
    0
}

/// 向数组添加对象
#[no_mangle]
pub extern "C" fn qi_json_array_push_object(array_id: i64, obj_id: i64) -> i64 {
    if array_id <= 0 || obj_id <= 0 {
        return 0;
    }

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        // 获取对象的克隆
        if let Some(obj) = map.get(&(obj_id as u64)).cloned() {
            if let Some(Value::Array(ref mut array)) = map.get_mut(&(array_id as u64)) {
                array.push(obj);
                return 1;
            }
        }
    }
    0
}

// ============================================================================
// JSON数组访问 (JSON Array Access)
// ============================================================================

/// 从数组获取字符串
#[no_mangle]
pub extern "C" fn qi_json_array_get_string(array_id: i64, index: i64) -> *mut c_char {
    // 越界/无效/非字符串 → 空 RC 串（不是 null，防下游拼接/打印崩坏）。
    let empty = || crate::stdlib::qi_str::rc_cstr_from_str("");
    if array_id <= 0 || index < 0 {
        return empty();
    }
    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Array(ref array)) = map.get(&(array_id as u64)) {
            if let Some(Value::String(ref s)) = array.get(index as usize) {
                return crate::stdlib::qi_str::rc_cstr_from_str(s);
            }
        }
    }
    empty()
}

/// 从数组获取整数
#[no_mangle]
pub extern "C" fn qi_json_array_get_int(array_id: i64, index: i64) -> i64 {
    if array_id <= 0 || index < 0 {
        return 0;
    }

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Array(ref array)) = map.get(&(array_id as u64)) {
            if let Some(Value::Number(ref n)) = array.get(index as usize) {
                return n.as_i64().unwrap_or(0);
            }
        }
    }
    0
}

/// 从数组获取浮点数
#[no_mangle]
pub extern "C" fn qi_json_array_get_float(array_id: i64, index: i64) -> f64 {
    if array_id <= 0 || index < 0 {
        return 0.0;
    }

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Array(ref array)) = map.get(&(array_id as u64)) {
            if let Some(Value::Number(ref n)) = array.get(index as usize) {
                return n.as_f64().unwrap_or(0.0);
            }
        }
    }
    0.0
}

/// 从数组获取布尔
#[no_mangle]
pub extern "C" fn qi_json_array_get_bool(array_id: i64, index: i64) -> i64 {
    if array_id <= 0 || index < 0 {
        return 0;
    }

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Array(ref array)) = map.get(&(array_id as u64)) {
            if let Some(Value::Bool(b)) = array.get(index as usize) {
                return if *b { 1 } else { 0 };
            }
        }
    }
    0
}

/// 从数组获取对象
#[no_mangle]
pub extern "C" fn qi_json_array_get_object(array_id: i64, index: i64) -> i64 {
    if array_id <= 0 || index < 0 {
        return 0;
    }

    // 先获取对象的克隆
    let cloned_obj = {
        let storage = JSON_VALUES.lock().unwrap();
        if let Some(ref map) = *storage {
            if let Some(Value::Array(ref array)) = map.get(&(array_id as u64)) {
                if let Some(obj) = array.get(index as usize) {
                    if obj.is_object() {
                        Some(obj.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };

    // 如果成功获取，创建新ID并存储
    if let Some(obj) = cloned_obj {
        let new_id = next_json_id();
        let mut storage = JSON_VALUES.lock().unwrap();
        if let Some(ref mut map) = *storage {
            map.insert(new_id, obj);
            return new_id as i64;
        }
    }
    0
}

// ============================================================================
// 工具函数 (Utility Functions)
// ============================================================================

/// 获取数组长度
#[no_mangle]
pub extern "C" fn qi_json_array_length(array_id: i64) -> i64 {
    if array_id <= 0 {
        return 0;
    }

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Array(ref array)) = map.get(&(array_id as u64)) {
            return array.len() as i64;
        }
    }
    0
}

/// 检查对象是否包含键（值为 null 也算不存在——LLM 常输出 null 表「缺失」，
/// 询问::<T> 的 选项<T> 可选字段靠这个语义区分 有/无）
#[no_mangle]
pub extern "C" fn qi_json_has_key(obj_id: i64, key: *const c_char) -> i64 {
    if obj_id <= 0 || key.is_null() {
        return 0;
    }

    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s,
            Err(_) => return 0,
        }
    };

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
            return match obj.get(key_str) {
                Some(v) if !v.is_null() => 1,
                _ => 0,
            };
        }
    }
    0
}

/// JSON 语义相等：对象**不看键序**，数字**按值**比（1 与 1.0 相等）。
///
/// 不能直接用 `Value == Value`：serde_json 的 `Number` 比的是内部表示，
/// `1`（整数）和 `1.0`（浮点）不相等 —— 而 JSON 只有一种数字类型，
/// 测试框架里「模型回 1.0、期望写 1」判不等只会制造噪音。
/// 对象这里自己逐键比，不依赖 preserve_order 下 IndexMap 的比较语义。
fn json_semantic_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| json_semantic_eq(v, w)))
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| json_semantic_eq(v, w))
        }
        (Value::Number(x), Value::Number(y)) => json_number_eq(x, y),
        _ => a == b,
    }
}

fn json_number_eq(x: &Number, y: &Number) -> bool {
    if let (Some(i), Some(j)) = (x.as_i64(), y.as_i64()) {
        return i == j;
    }
    if let (Some(i), Some(j)) = (x.as_u64(), y.as_u64()) {
        return i == j;
    }
    match (x.as_f64(), y.as_f64()) {
        (Some(i), Some(j)) => i == j,
        _ => false,
    }
}

/// 两个 JSON 句柄是否语义相等（见 json_semantic_eq）。任一句柄无效返回 0。
#[no_mangle]
pub extern "C" fn qi_json_equal(a_id: i64, b_id: i64) -> i64 {
    if a_id <= 0 || b_id <= 0 {
        return 0;
    }
    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let (Some(a), Some(b)) = (map.get(&(a_id as u64)), map.get(&(b_id as u64))) {
            return json_semantic_eq(a, b) as i64;
        }
    }
    0
}

/// 转换为JSON字符串
#[no_mangle]
pub extern "C" fn qi_json_to_string(json_id: i64) -> *mut c_char {
    if json_id <= 0 {
        return std::ptr::null_mut();
    }

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(value) = map.get(&(json_id as u64)) {
            if let Ok(json_str) = serde_json::to_string(value) {
                return crate::stdlib::qi_str::rc_cstr_from_string(json_str);
            }
        }
    }
    std::ptr::null_mut()
}

/// 转换为格式化JSON字符串
#[no_mangle]
pub extern "C" fn qi_json_to_string_pretty(json_id: i64) -> *mut c_char {
    if json_id <= 0 {
        return std::ptr::null_mut();
    }

    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(value) = map.get(&(json_id as u64)) {
            if let Ok(json_str) = serde_json::to_string_pretty(value) {
                return crate::stdlib::qi_str::rc_cstr_from_string(json_str);
            }
        }
    }
    std::ptr::null_mut()
}

/// 从JSON字符串解析
#[no_mangle]
pub extern "C" fn qi_json_decode(json_str: *const c_char) -> i64 {
    if json_str.is_null() {
        return 0;
    }

    let json_string = unsafe {
        match CStr::from_ptr(json_str).to_str() {
            Ok(s) => s,
            Err(_) => return 0,
        }
    };

    if let Ok(value) = serde_json::from_str::<Value>(json_string) {
        init_json_storage();
        let id = next_json_id();

        let mut storage = JSON_VALUES.lock().unwrap();
        if let Some(ref mut map) = *storage {
            map.insert(id, value);
            return id as i64;
        }
    }
    0
}

/// 编码（暂时等同于to_string，为了API一致性）
#[no_mangle]
pub extern "C" fn qi_json_encode(json_str: *const c_char) -> *mut c_char {
    // 此函数实际上与decode+to_string组合使用
    // 为了简化，这里返回输入的副本
    if json_str.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        match CStr::from_ptr(json_str).to_str() {
            Ok(s) => crate::stdlib::qi_str::rc_cstr_from_str(s),
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// 从 "键=值;键2=值2" 简写创建 JSON 字符串
#[no_mangle]
pub extern "C" fn qi_json_from_pairs(pairs: *const c_char) -> *mut c_char {
    if pairs.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let text = CStr::from_ptr(pairs).to_string_lossy().to_string();
        let mut obj = Map::new();

        for item in text.split(|c| c == ';' || c == '\n') {
            let cleanup_items = item.trim();
            if cleanup_items.is_empty() {
                continue;
            }

            if let Some((key, val)) = cleanup_items.split_once('=') {
                let key = key.trim();
                let val = val.trim();
                if !key.is_empty() {
                    obj.insert(key.to_string(), Value::String(val.to_string()));
                }
            }
        }

        if obj.is_empty() {
            obj.insert("结果".to_string(), Value::String(text));
        }

        crate::stdlib::qi_str::rc_cstr_from_string(Value::Object(obj).to_string())
    }
}

/// 从普通文本创建 {"结果":"..."} JSON 字符串
#[no_mangle]
pub extern "C" fn qi_json_from_text(text: *const c_char) -> *mut c_char {
    if text.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let text = CStr::from_ptr(text).to_string_lossy().to_string();
        let mut obj = Map::new();
        obj.insert("结果".to_string(), Value::String(text));
        crate::stdlib::qi_str::rc_cstr_from_string(Value::Object(obj).to_string())
    }
}

/// 释放JSON对象
#[no_mangle]
pub extern "C" fn qi_json_free(json_id: i64) -> i64 {
    if json_id <= 0 {
        return 0;
    }

    let mut storage = JSON_VALUES.lock().unwrap();
    if let Some(ref mut map) = *storage {
        if map.remove(&(json_id as u64)).is_some() {
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::json_semantic_eq;

    fn eq(a: &str, b: &str) -> bool {
        json_semantic_eq(
            &serde_json::from_str(a).unwrap(),
            &serde_json::from_str(b).unwrap(),
        )
    }

    #[test]
    fn semantic_eq_ignores_key_order() {
        assert!(eq(r#"{"a":1,"b":[1,2]}"#, r#"{"b":[1,2],"a":1}"#));
        assert!(eq(r#"{"x":{"p":1,"q":2}}"#, r#"{"x":{"q":2,"p":1}}"#));
    }

    #[test]
    fn semantic_eq_compares_numbers_by_value() {
        assert!(eq("1", "1.0"));
        assert!(eq(r#"{"n":2}"#, r#"{"n":2.0}"#));
        assert!(!eq("1", "1.5"));
    }

    #[test]
    fn semantic_eq_is_strict_where_it_should_be() {
        // 数组有序、多一个键、类型不同 —— 都不相等
        assert!(!eq("[1,2]", "[2,1]"));
        assert!(!eq(r#"{"a":1}"#, r#"{"a":1,"b":2}"#));
        assert!(!eq(r#"{"a":"1"}"#, r#"{"a":1}"#));
        assert!(!eq("null", "false"));
    }

    use super::*;
    use std::ffi::CString;

    #[test]
    fn test_json_object_creation() {
        let obj_id = qi_json_create_object();
        assert!(obj_id > 0);
        assert_eq!(qi_json_free(obj_id), 1);
    }

    #[test]
    fn test_json_array_creation() {
        let array_id = qi_json_create_array();
        assert!(array_id > 0);
        assert_eq!(qi_json_free(array_id), 1);
    }

    #[test]
    fn test_json_set_get_string() {
        let obj_id = qi_json_create_object();
        let key = CString::new("name").unwrap();
        let value = CString::new("Alice").unwrap();

        assert_eq!(qi_json_set_string(obj_id, key.as_ptr(), value.as_ptr()), 1);

        let result = qi_json_get_string(obj_id, key.as_ptr());
        assert!(!result.is_null());

        let result_str = unsafe { CStr::from_ptr(result).to_str().unwrap() };
        assert_eq!(result_str, "Alice");

        qi_json_free(obj_id);
    }

    #[test]
    fn test_json_set_get_int() {
        let obj_id = qi_json_create_object();
        let key = CString::new("age").unwrap();

        assert_eq!(qi_json_set_int(obj_id, key.as_ptr(), 25), 1);
        assert_eq!(qi_json_get_int(obj_id, key.as_ptr()), 25);

        qi_json_free(obj_id);
    }

    #[test]
    fn test_json_array_operations() {
        let array_id = qi_json_create_array();
        let value1 = CString::new("item1").unwrap();
        let value2 = CString::new("item2").unwrap();

        assert_eq!(qi_json_array_push_string(array_id, value1.as_ptr()), 1);
        assert_eq!(qi_json_array_push_string(array_id, value2.as_ptr()), 1);
        assert_eq!(qi_json_array_length(array_id), 2);

        let result = qi_json_array_get_string(array_id, 0);
        assert!(!result.is_null());
        let result_str = unsafe { CStr::from_ptr(result).to_str().unwrap() };
        assert_eq!(result_str, "item1");

        qi_json_free(array_id);
    }

    #[test]
    fn test_json_to_string() {
        let obj_id = qi_json_create_object();
        let key = CString::new("test").unwrap();
        let value = CString::new("value").unwrap();

        qi_json_set_string(obj_id, key.as_ptr(), value.as_ptr());

        let json_str = qi_json_to_string(obj_id);
        assert!(!json_str.is_null());

        let json_string = unsafe { CStr::from_ptr(json_str).to_str().unwrap() };
        assert!(json_string.contains("test"));
        assert!(json_string.contains("value"));

        qi_json_free(obj_id);
    }
}

/// 枚举序号：在逗号分隔的候选名 `names` 里找 `value` 的下标（0 起）。
/// 用于 `询问::<T>` 反序列化枚举字段——无载荷枚举的值就是变体序号(tag)。
/// 找不到返回 0（默认落到第一个变体，比 -1 安全：-1 不是合法 tag）。
#[no_mangle]
pub extern "C" fn qi_json_enum_tag(names: *const c_char, value: *const c_char) -> i64 {
    if names.is_null() || value.is_null() {
        return 0;
    }
    let names = unsafe { CStr::from_ptr(names) }.to_string_lossy();
    let value = unsafe { CStr::from_ptr(value) }.to_string_lossy();
    let v = value.trim();
    for (i, n) in names.split(',').enumerate() {
        if n.trim() == v {
            return i as i64;
        }
    }
    // 容错第二轮：模型偶尔在变体名后附加装饰（如「需补材料(需 参数1)」）——
    // 值以候选名开头即命中。只做 值.starts_with(名)（保守方向），避免把
    // 「需补」这类残串错配到「需补材料」。
    if !v.is_empty() {
        for (i, n) in names.split(',').enumerate() {
            let n = n.trim();
            if !n.is_empty() && v.starts_with(n) {
                return i as i64;
            }
        }
    }
    0
}

// ───────── JSON 数组 → Qi 原生数组（询问::<T> 数组字段反序列化用） ─────────
//
// Qi 数组布局（与 codegen 数组字面量同构）：ptr → [长度:i64][elem0:8B][elem1:8B]...
// 本体 qi_obj_alloc(rc=1) 交出（OWNED）；字符串元素每个 rc_cstr(rc=1)，
// 数组释放时按元素类型级联回收。缺键/非数组/元素类型不符 → 空数组(len=0)，绝不 null。

/// 分配 n 槽指针数组（`询问::<T>` 数组of结构体字段反序列化用）。
/// 布局同 Qi 原生数组：ptr → [长度:i64][槽0:8B]...；qi_obj_alloc 已零初始化
/// （槽全 null，元素逐个填入前 release 旧值安全），rc=1 交出（OWNED）。
/// n<0 按 0（空数组，绝不 null）。
#[no_mangle]
pub extern "C" fn qi_json_alloc_obj_array(n: i64) -> *mut std::os::raw::c_void {
    let n = if n < 0 { 0 } else { n as usize };
    let p = super::rc_obj::qi_obj_alloc(((n + 1) * 8) as i64);
    unsafe {
        *(p as *mut i64) = n as i64;
    }
    p as *mut std::os::raw::c_void
}

fn new_qi_array(slot: &[i64]) -> *mut std::os::raw::c_void {
    let n = slot.len();
    let p = super::rc_obj::qi_obj_alloc(((n + 1) * 8) as i64);
    unsafe {
        *(p as *mut i64) = n as i64;
        std::ptr::copy_nonoverlapping(slot.as_ptr(), (p as *mut i64).add(1), n);
    }
    p as *mut std::os::raw::c_void
}

/// 取字段并**按显示形态**转成字符串：字符串原样、数字/布尔转字面量、
/// null 和缺字段都给空串、对象/数组给紧凑 JSON。
///
/// 为什么必须有：`获取字符串` 只认 Value::String，字段是数字时返回**空串**。
/// 于是「把一批行渲染成表格」这件事在通用代码里做不了 —— 你不知道每列是什么
/// 类型，也就不知道该调 获取字符串 还是 获取整数 还是 获取浮点数，
/// 猜错就是一列空白。而一列空白看起来像「数据本来就没有」，不像 bug。
///
/// 数字不做任何格式化（不加千分位、不截精度）—— 这是**取值**，
/// 展示层要千分位是展示层的事，在这儿加了就没法关掉了。
/// 浮点整值打成 "3" 而不是 "3.0"：serde_json 的 f64 显示行为，
/// 表格里 "3" 比 "3.0" 常见得多。
#[no_mangle]
pub extern "C" fn qi_json_get_display(obj_id: i64, key: *const c_char) -> *mut c_char {
    // 跟 获取字符串 同一个哨兵：字符串在 Qi 里永不该为 null
    let empty = || crate::stdlib::qi_str::rc_cstr_from_str("");
    if obj_id <= 0 || key.is_null() {
        return empty();
    }
    let key_str = unsafe {
        match CStr::from_ptr(key).to_str() {
            Ok(s) => s,
            Err(_) => return empty(),
        }
    };
    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
            if let Some(v) = obj.get(key_str) {
                let s = match v {
                    Value::Null => String::new(),
                    Value::String(s) => s.clone(),
                    Value::Bool(b) => (if *b { "真" } else { "假" }).to_string(),
                    other_item => other_item.to_string(),
                };
                return crate::stdlib::qi_str::rc_cstr_from_str(&s);
            }
        }
    }
    empty()
}

/// 对象的键列表 → Qi 字符串数组。
///
/// 补的是一个基本缺口：JSON 模块能按名字取字段，却**没法把一个对象的键遍历一遍**。
/// 「把上来的表单载荷合并进已有的值」这类活儿因此写不了 —— 只能整体替换，
/// 于是框架自己塞进载荷的保留键也会跟着变成业务数据。
#[no_mangle]
pub extern "C" fn qi_json_object_keys(obj_id: i64) -> *mut std::os::raw::c_void {
    let key: Vec<String> = {
        let storage = JSON_VALUES.lock().unwrap();
        match *storage {
            Some(ref map) => match map.get(&(obj_id as u64)) {
                Some(Value::Object(obj)) => obj.keys().cloned().collect(),
                _ => Vec::new(),
            },
            None => Vec::new(),
        }
    };
    let slot: Vec<i64> = key
        .iter()
        .map(|k| crate::stdlib::qi_str::rc_cstr_from_str(k) as i64)
        .collect();
    new_qi_array(&slot)
}

fn get_field_array(obj_id: i64, key: *const c_char) -> Option<Vec<Value>> {
    if obj_id <= 0 || key.is_null() {
        return None;
    }
    let key_str = unsafe { CStr::from_ptr(key) }.to_str().ok()?.to_string();
    let storage = JSON_VALUES.lock().unwrap();
    if let Some(ref map) = *storage {
        if let Some(Value::Object(ref obj)) = map.get(&(obj_id as u64)) {
            if let Some(Value::Array(ref a)) = obj.get(&key_str) {
                return Some(a.clone());
            }
        }
    }
    None
}

/// 对象字段(JSON 数组) → Qi 字符串数组。非字符串元素按其 JSON 文本序列化。
#[no_mangle]
pub extern "C" fn qi_json_field_str_array(
    obj_id: i64,
    key: *const c_char,
) -> *mut std::os::raw::c_void {
    let a = get_field_array(obj_id, key).unwrap_or_default();
    let slot: Vec<i64> = a
        .iter()
        .map(|v| {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            crate::stdlib::qi_str::rc_cstr_from_str(&s) as i64
        })
        .collect();
    new_qi_array(&slot)
}

/// 对象字段(JSON 数组) → Qi 整数数组。非整数元素按 0。
#[no_mangle]
pub extern "C" fn qi_json_field_int_array(
    obj_id: i64,
    key: *const c_char,
) -> *mut std::os::raw::c_void {
    let a = get_field_array(obj_id, key).unwrap_or_default();
    let slot: Vec<i64> = a.iter().map(|v| v.as_i64().unwrap_or(0)).collect();
    new_qi_array(&slot)
}

/// 对象字段(JSON 数组) → Qi 浮点数组。非数字元素按 0.0。
#[no_mangle]
pub extern "C" fn qi_json_field_float_array(
    obj_id: i64,
    key: *const c_char,
) -> *mut std::os::raw::c_void {
    let a = get_field_array(obj_id, key).unwrap_or_default();
    let slot: Vec<i64> = a
        .iter()
        .map(|v| v.as_f64().unwrap_or(0.0).to_bits() as i64)
        .collect();
    new_qi_array(&slot)
}
