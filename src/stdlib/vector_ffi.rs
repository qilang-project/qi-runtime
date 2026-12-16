//! 向量模块 FFI —— 直接按 **Qi 数组内存布局** 收发，Qi 侧零出参缓冲。
//!
//! Qi 数组布局（见 qi/src/codegen/inkwell_gen/数组.rs）：
//! ```text
//! ptr → [长度:i64][elem0:8字节][elem1:8字节]...
//! ```
//! 浮点数组元素槽存 f64 位模式。本模块所有入参数组按 f64 元素解读
//! （整数数组误入会算出垃圾值 —— 调用方须传浮点数组，如 `[1.0, 2.0]`）。
//!
//! 约定：
//! - 入参数组一律**借用读**（不私藏指针、不释放）；
//! - 返回数组一律经 [`qi_obj_alloc`] 分配（带 RC header，rc=1 交出），
//!   QI_ARC=1 时 codegen 的 `qi.release.arr.v` 可正确回收；QI_ARC=0 时
//!   与 codegen 自身的 qi_runtime_alloc 数组同样不回收（该模式常态）；
//! - 维度不匹配 / 空指针 / 零向量归一化 → 返回 0.0 或零向量，并发一次性
//!   防御日志（宁保守，绝不崩）。

// FFI 入口按 C ABI 收裸指针（codegen 直接 call），内部对空指针/坏长度头
// 自防御，无法也不应标 unsafe（LLVM 侧不认识 Rust 的 unsafe）。
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::rc_obj::qi_obj_alloc;
use super::vector::Vector;
use std::sync::atomic::{AtomicBool, Ordering};

/// 防御长度上限：长度头超出此值视为坏指针/类型混淆（不是浮点数组）。
const MAX_LEN: i64 = 1 << 32;

/// 一次性防御日志（进程级，首次异常入参提示后静默）。
static WARNED: AtomicBool = AtomicBool::new(false);

#[cold]
fn warn_once(msg: &str) {
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "[qi-vector] {}（后续同类情况将静默处理，不再重复警告）",
            msg
        );
    }
}

/// 按 Qi 数组布局借用读一个 f64 切片。空指针 / 长度头异常 → None。
unsafe fn read_float_array<'a>(p: *const u8) -> Option<&'a [f64]> {
    if p.is_null() {
        return None;
    }
    let len = *(p as *const i64);
    if !(0..=MAX_LEN).contains(&len) {
        return None;
    }
    Some(std::slice::from_raw_parts(
        (p as *const f64).add(1),
        len as usize,
    ))
}

/// 按 Qi 数组布局分配返回数组（qi_obj_alloc：RC header + 长度头 + 元素）。
fn alloc_return_array(elem: &[f64]) -> *mut u8 {
    let n = elem.len();
    // (n+1) 槽：0 号长度头，其余元素，每槽 8 字节（与 codegen 数组字面量同构）
    let p = qi_obj_alloc(((n + 1) * 8) as i64);
    unsafe {
        *(p as *mut i64) = n as i64;
        std::ptr::copy_nonoverlapping(elem.as_ptr(), (p as *mut f64).add(1), n);
    }
    p
}

/// 向量点积：`向量.点积(数组, 数组) : 浮点数`。
/// 空指针 / 维度不匹配 → 0.0（一次性防御日志）。
#[no_mangle]
pub extern "C" fn qi_vector_dot(a: *const u8, b: *const u8) -> f64 {
    unsafe {
        let (lhs, rhs) = match (read_float_array(a), read_float_array(b)) {
            (Some(x), Some(y)) => (x, y),
            _ => {
                warn_once("点积: 无效数组指针，返回 0.0");
                return 0.0;
            }
        };
        match Vector::from_slice(lhs).dot(&Vector::from_slice(rhs)) {
            Ok(v) => v,
            Err(_) => {
                warn_once("点积: 向量维度不匹配，返回 0.0");
                0.0
            }
        }
    }
}

/// 向量加法：`向量.add(数组, 数组) : 数组`（返回新数组，rc=1 交出）。
/// 空指针 / 维度不匹配 → 零长度数组（一次性防御日志）。
#[no_mangle]
pub extern "C" fn qi_vector_add(a: *const u8, b: *const u8) -> *mut u8 {
    unsafe {
        let (lhs, rhs) = match (read_float_array(a), read_float_array(b)) {
            (Some(x), Some(y)) => (x, y),
            _ => {
                warn_once("加: 无效数组指针，返回空数组");
                return alloc_return_array(&[]);
            }
        };
        match Vector::from_slice(lhs).add(&Vector::from_slice(rhs)) {
            Ok(v) => alloc_return_array(&v.elem),
            Err(_) => {
                warn_once("加: 向量维度不匹配，返回空数组");
                alloc_return_array(&[])
            }
        }
    }
}

/// 向量长度（模）：`向量.长度(数组) : 浮点数`。空指针 → 0.0。
#[no_mangle]
pub extern "C" fn qi_vector_magnitude(a: *const u8) -> f64 {
    unsafe {
        match read_float_array(a) {
            Some(x) => Vector::from_slice(x).norm(),
            None => {
                warn_once("长度: 无效数组指针，返回 0.0");
                0.0
            }
        }
    }
}

/// 向量归一化：`向量.归一化(数组) : 数组`（返回新数组，rc=1 交出）。
/// 零向量 → 同长度零向量；空指针 → 零长度数组（一次性防御日志）。
#[no_mangle]
pub extern "C" fn qi_vector_normalize(a: *const u8) -> *mut u8 {
    unsafe {
        let lhs = match read_float_array(a) {
            Some(x) => x,
            None => {
                warn_once("归一化: 无效数组指针，返回空数组");
                return alloc_return_array(&[]);
            }
        };
        match Vector::from_slice(lhs).normalize() {
            Ok(v) => alloc_return_array(&v.elem),
            Err(_) => {
                warn_once("归一化: 零向量，返回同长度零向量");
                alloc_return_array(&vec![0.0; lhs.len()])
            }
        }
    }
}

/// 向量数乘：`向量.数乘(数组, 浮点数) : 数组`（返回新数组，rc=1 交出）。
#[no_mangle]
pub extern "C" fn qi_vector_scale(a: *const u8, scalar: f64) -> *mut u8 {
    unsafe {
        match read_float_array(a) {
            Some(x) => alloc_return_array(&Vector::from_slice(x).scale(scalar).elem),
            None => {
                warn_once("数乘: 无效数组指针，返回空数组");
                alloc_return_array(&[])
            }
        }
    }
}

/// 余弦相似度：`向量.余弦相似度(数组, 数组) : 浮点数`。
/// 空指针 / 维度不匹配 / 任一零向量 → 0.0（一次性防御日志）。
#[no_mangle]
pub extern "C" fn qi_vector_cosine_similarity(a: *const u8, b: *const u8) -> f64 {
    unsafe {
        let (lhs, rhs) = match (read_float_array(a), read_float_array(b)) {
            (Some(x), Some(y)) => (x, y),
            _ => {
                warn_once("余弦相似度: 无效数组指针，返回 0.0");
                return 0.0;
            }
        };
        let (v1, v2) = (Vector::from_slice(lhs), Vector::from_slice(rhs));
        let dot = match v1.dot(&v2) {
            Ok(v) => v,
            Err(_) => {
                warn_once("余弦相似度: 向量维度不匹配，返回 0.0");
                return 0.0;
            }
        };
        let norm_prod = v1.norm() * v2.norm();
        if norm_prod == 0.0 {
            warn_once("余弦相似度: 含零向量，返回 0.0");
            return 0.0;
        }
        dot / norm_prod
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdlib::rc_obj::{qi_obj_dec, qi_obj_free};

    /// 按 Qi 数组布局造一个测试数组（[len][f64 位模式...]）。
    fn make_qi_array(vals: &[f64]) -> Vec<i64> {
        let mut v = vec![vals.len() as i64];
        v.extend(vals.iter().map(|f| f.to_bits() as i64));
        v
    }

    fn ptr(buf: &[i64]) -> *const u8 {
        buf.as_ptr() as *const u8
    }

    /// 读返回数组内容并按 RC 约定释放（rc=1 交出 → dec 到 0 后 free）。
    fn take_and_free(p: *mut u8) -> Vec<f64> {
        assert!(!p.is_null());
        let out = unsafe { read_float_array(p).expect("返回数组布局非法").to_vec() };
        assert_eq!(qi_obj_dec(p), 1, "返回数组必须 rc=1 交出");
        qi_obj_free(p);
        out
    }

    #[test]
    fn dot_qi_layout() {
        let a = make_qi_array(&[1.0, 2.0, 3.0]);
        let b = make_qi_array(&[4.0, 5.0, 6.0]);
        assert_eq!(qi_vector_dot(ptr(&a), ptr(&b)), 32.0);
    }

    #[test]
    fn dot_mismatch_returns_zero() {
        let a = make_qi_array(&[1.0, 2.0]);
        let b = make_qi_array(&[1.0, 2.0, 3.0]);
        assert_eq!(qi_vector_dot(ptr(&a), ptr(&b)), 0.0);
        assert_eq!(qi_vector_dot(std::ptr::null(), ptr(&b)), 0.0);
    }

    #[test]
    fn add_returns_new_rc_array() {
        let a = make_qi_array(&[1.0, 2.0]);
        let b = make_qi_array(&[3.0, 4.5]);
        let out = take_and_free(qi_vector_add(ptr(&a), ptr(&b)));
        assert_eq!(out, vec![4.0, 6.5]);
    }

    #[test]
    fn add_mismatch_returns_empty() {
        let a = make_qi_array(&[1.0]);
        let b = make_qi_array(&[1.0, 2.0]);
        let out = take_and_free(qi_vector_add(ptr(&a), ptr(&b)));
        assert!(out.is_empty());
    }

    #[test]
    fn magnitude_3_4_5() {
        let a = make_qi_array(&[3.0, 4.0]);
        assert_eq!(qi_vector_magnitude(ptr(&a)), 5.0);
        assert_eq!(qi_vector_magnitude(std::ptr::null()), 0.0);
    }

    #[test]
    fn normalize_unit_length() {
        let a = make_qi_array(&[3.0, 4.0]);
        let out = take_and_free(qi_vector_normalize(ptr(&a)));
        assert_eq!(out, vec![0.6, 0.8]);
        // 零向量 → 同长度零向量，不崩
        let z = make_qi_array(&[0.0, 0.0, 0.0]);
        let out = take_and_free(qi_vector_normalize(ptr(&z)));
        assert_eq!(out, vec![0.0, 0.0, 0.0]);
    }

    #[test]
    fn scale_by_scalar() {
        let a = make_qi_array(&[1.5, -2.0, 0.0]);
        let out = take_and_free(qi_vector_scale(ptr(&a), 2.0));
        assert_eq!(out, vec![3.0, -4.0, 0.0]);
    }

    #[test]
    fn cosine_parallel_and_orthogonal() {
        let a = make_qi_array(&[2.0, 0.0]);
        let b = make_qi_array(&[7.5, 0.0]);
        assert!((qi_vector_cosine_similarity(ptr(&a), ptr(&b)) - 1.0).abs() < 1e-10);
        let c = make_qi_array(&[0.0, 3.0]);
        assert!(qi_vector_cosine_similarity(ptr(&a), ptr(&c)).abs() < 1e-10);
        // 零向量 → 0.0
        let z = make_qi_array(&[0.0, 0.0]);
        assert_eq!(qi_vector_cosine_similarity(ptr(&a), ptr(&z)), 0.0);
    }

    #[test]
    fn bogus_length_header_rejected() {
        // 长度头是垃圾（负数 / 天文数字）→ 按无效数组处理，不越界读
        let bad = vec![-3i64, 0, 0];
        assert_eq!(qi_vector_magnitude(ptr(&bad)), 0.0);
        let bad2 = vec![i64::MAX, 0, 0];
        assert_eq!(qi_vector_dot(ptr(&bad2), ptr(&bad2)), 0.0);
    }
}
