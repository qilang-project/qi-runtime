//! 语言级泛型 `字典<K, V>` 的 RC 运行时实现。
//!
//! 内存布局与 `qi_str::BufHeader` / `rc_obj::ObjHeader` / `closure_ffi::CloHeader` 同形：
//! `ptr - 24` 处存放 24 字节 RC 头（`magic = QI_DICT_MAGIC`, `refcount`, `flags`），
//! 与字符串/对象/闭包跨 magic 互认，并接入 `QI_RC_REPORT=1` 的 `LIVE_OBJS` 活跃计数。
//!
//! - 键支持字符串（UTF-8 内容哈希与比较，查/删零堆分配）和 64 位标量位模式（整数/浮点/布尔）。
//! - 值统一按 64 位槽存储；若 `val_is_rc != 0`，写入时先 retain 新值再 release 被覆写的旧值
//!   （自赋值安全），删除/清空/引用归零时经 `val_dtor`（若提供）或 `qi_rc_release_any` 级联释放。

#![allow(non_snake_case)]

use ahash::RandomState;
use hashbrown::hash_map::RawEntryMut;
use hashbrown::HashMap;
use std::borrow::Borrow;
use std::ffi::{c_void, CStr};
use std::hash::{BuildHasher, Hash, Hasher};
use std::os::raw::c_char;
use std::sync::atomic::{AtomicI64, Ordering};

use super::qi_str::{rc_cstr_as_str, rc_cstr_from_str, IMMORTAL_RC, QI_STR_MAGIC};
use super::rc_obj::{
    diag_obj_alloc, diag_obj_free, qi_obj_alloc, qi_obj_retain, qi_rc_release_any,
};

/// 字典 RC 对象识别 magic —— "QIDICT1"（≠ STR/OBJ/CLO magic）。
pub const QI_DICT_MAGIC: u64 = 0x5149_4449_4354_0001;

const HEADER_SIZE: usize = 24;

#[repr(C)]
struct DictHeader {
    magic: u64,
    refcount: AtomicI64,
    flags: i64,
}

const _: () = assert!(std::mem::size_of::<DictHeader>() == HEADER_SIZE);

/// 静态不朽空字符串 `""`（用于 `字典<K, 字符串>` 缺键下标读取的 BORROWED 返回值）。
#[repr(C)]
struct ImmortalEmptyStr {
    magic: u64,
    refcount: i64,
    capacity: i64,
    nul: u8,
}

static IMMORTAL_EMPTY_STR: ImmortalEmptyStr = ImmortalEmptyStr {
    magic: QI_STR_MAGIC,
    refcount: IMMORTAL_RC,
    capacity: 0,
    nul: 0,
};

#[inline]
fn immortal_empty_str_ptr() -> *const u8 {
    &IMMORTAL_EMPTY_STR.nul as *const u8
}

type ValDtor = extern "C" fn(*mut u8);

/// 短键内联上限（字节）：15 字节 + 1 字节长度 = 16，枚举整体 24 字节，与 String 同大。
/// ≤15 字节的字符串键（如 `"k123456"` / 字段名 / JSON 键）零堆分配、零指针跳转。
const INLINE_KEY_CAP: usize = 15;

enum DictKey {
    Inline { len: u8, buf: [u8; INLINE_KEY_CAP] },
    Heap(Box<str>),
}

impl DictKey {
    #[inline(always)]
    fn as_str(&self) -> &str {
        match self {
            DictKey::Inline { len, buf } => unsafe {
                std::str::from_utf8_unchecked(buf.get_unchecked(..*len as usize))
            },
            DictKey::Heap(s) => s,
        }
    }
}

impl From<&str> for DictKey {
    #[inline(always)]
    fn from(s: &str) -> Self {
        if s.len() <= INLINE_KEY_CAP {
            let mut buf = [0u8; INLINE_KEY_CAP];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            DictKey::Inline {
                len: s.len() as u8,
                buf,
            }
        } else {
            DictKey::Heap(s.into())
        }
    }
}

impl PartialEq for DictKey {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for DictKey {}

impl Hash for DictKey {
    #[inline(always)]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state)
    }
}

impl Borrow<str> for DictKey {
    #[inline(always)]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

enum DictStorage {
    Str(HashMap<DictKey, i64, RandomState>),
    Int(HashMap<i64, i64, RandomState>),
}

struct QiDict {
    storage: DictStorage,
    val_is_rc: bool,
    val_dtor: Option<ValDtor>,
}

impl QiDict {
    #[inline]
    fn retain_val(&self, v: i64) {
        if self.val_is_rc && v != 0 {
            qi_obj_retain(v as usize as *const u8);
        }
    }

    #[inline]
    fn release_val(&self, v: i64) {
        if self.val_is_rc && v != 0 {
            let p = v as usize as *mut u8;
            if let Some(dtor) = self.val_dtor {
                dtor(p);
            } else {
                qi_rc_release_any(p);
            }
        }
    }

    fn clear_entries(&mut self) {
        if self.val_is_rc {
            match &mut self.storage {
                DictStorage::Str(map) => {
                    for (_, v) in map.drain() {
                        if v != 0 {
                            let p = v as usize as *mut u8;
                            if let Some(dtor) = self.val_dtor {
                                dtor(p);
                            } else {
                                qi_rc_release_any(p);
                            }
                        }
                    }
                }
                DictStorage::Int(map) => {
                    for (_, v) in map.drain() {
                        if v != 0 {
                            let p = v as usize as *mut u8;
                            if let Some(dtor) = self.val_dtor {
                                dtor(p);
                            } else {
                                qi_rc_release_any(p);
                            }
                        }
                    }
                }
            }
        } else {
            match &mut self.storage {
                DictStorage::Str(map) => map.clear(),
                DictStorage::Int(map) => map.clear(),
            }
        }
    }
}

impl Drop for QiDict {
    fn drop(&mut self) {
        self.clear_entries();
    }
}

#[repr(C)]
struct QiDictAlloc {
    header: DictHeader,
    inner: QiDict,
}

const _: () = assert!(std::mem::offset_of!(QiDictAlloc, inner) == HEADER_SIZE);

#[inline]
unsafe fn alloc_of_mut(data: *mut u8) -> *mut QiDictAlloc {
    data.sub(HEADER_SIZE) as *mut QiDictAlloc
}

#[inline]
unsafe fn alloc_of(data: *const u8) -> *const QiDictAlloc {
    data.sub(HEADER_SIZE) as *const QiDictAlloc
}

#[inline(always)]
unsafe fn read_key_str<'a>(key: i64) -> &'a str {
    let ptr = key as usize as *const c_char;
    if ptr.is_null() {
        return "";
    }
    CStr::from_ptr(ptr).to_str().unwrap_or("")
}

#[inline(always)]
unsafe fn read_key_rc_str<'a>(key: i64) -> &'a str {
    let ptr = key as usize as *const c_char;
    rc_cstr_as_str(ptr)
}

#[inline(always)]
fn dict_set_str(map: &mut HashMap<DictKey, i64, RandomState>, k: &str, val: i64) -> Option<i64> {
    let hash = BuildHasher::hash_one(map.hasher(), k);
    match map.raw_entry_mut().from_key_hashed_nocheck(hash, k) {
        RawEntryMut::Occupied(mut e) => {
            let prev = *e.get();
            *e.get_mut() = val;
            Some(prev)
        }
        RawEntryMut::Vacant(e) => {
            e.insert_hashed_nocheck(hash, DictKey::from(k), val);
            None
        }
    }
}

/// 内部 retain（调用方已验过 QI_DICT_MAGIC）。
///
/// # Safety
/// `data - 24` 处必须是合法的 `QiDictAlloc`。
pub(crate) unsafe fn dict_retain_raw(data: *const u8) {
    let h = &(*alloc_of(data)).header;
    if h.refcount.load(Ordering::Relaxed) >= IMMORTAL_RC {
        return;
    }
    h.refcount.fetch_add(1, Ordering::Relaxed);
}

/// 内部 release（调用方已验过 QI_DICT_MAGIC）：归零时 drop 整个字典及所有 RC 值。
///
/// # Safety
/// 同 [`dict_retain_raw`]。
pub(crate) unsafe fn dict_release_raw(data: *const u8) {
    let raw = alloc_of_mut(data as *mut u8);
    let h = &(*raw).header;
    let rc = h.refcount.load(Ordering::Acquire);
    if rc >= IMMORTAL_RC {
        return;
    }
    if rc == 1 || h.refcount.fetch_sub(1, Ordering::AcqRel) == 1 {
        drop(Box::from_raw(raw));
        diag_obj_free();
    }
}

/// 新建一个 RC 管理的泛型字典（refcount = 1）。
/// - `key_is_str != 0`: 字符串键；否则 64 位标量键。
/// - `val_is_rc != 0`: 值受 RC 管理。
/// - `val_dtor`: 可选类型化值释放函数 `void (*)(void*)`；为 null 时回退 `qi_rc_release_any`。
#[no_mangle]
pub extern "C" fn qi_dict_new(key_is_str: i64, val_is_rc: i64, val_dtor: *const c_void) -> *mut u8 {
    let storage = if key_is_str != 0 {
        DictStorage::Str(HashMap::with_hasher(RandomState::new()))
    } else {
        DictStorage::Int(HashMap::with_hasher(RandomState::new()))
    };
    let dtor: Option<ValDtor> = if val_dtor.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*const c_void, ValDtor>(val_dtor) })
    };
    let boxed = Box::new(QiDictAlloc {
        header: DictHeader {
            magic: QI_DICT_MAGIC,
            refcount: AtomicI64::new(1),
            flags: 0,
        },
        inner: QiDict {
            storage,
            val_is_rc: val_is_rc != 0,
            val_dtor: dtor,
        },
    });
    diag_obj_alloc();
    let raw = Box::into_raw(boxed);
    unsafe { &mut (*raw).inner as *mut QiDict as *mut u8 }
}

/// 增引用（null 安全；跨 magic 委托）。
#[no_mangle]
pub extern "C" fn qi_dict_retain(p: *const u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        if magic == QI_DICT_MAGIC {
            dict_retain_raw(p);
        } else {
            qi_obj_retain(p);
        }
    }
}

/// 减引用并在归零时释放字典本体及其全部 RC 值（null 安全；跨 magic 委托）。
#[no_mangle]
pub extern "C" fn qi_dict_release(p: *const u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        if magic == QI_DICT_MAGIC {
            dict_release_raw(p);
        } else {
            qi_rc_release_any(p);
        }
    }
}

/// 插入或覆写键值对。RC 值遵循「先 retain 新值 → 写入 → release 旧值」的自赋值安全顺序。
#[no_mangle]
pub extern "C" fn qi_dict_set(p: *mut u8, key: i64, val: i64) {
    if p.is_null() {
        return;
    }
    unsafe {
        let dict = &mut *(p as *mut QiDict);
        dict.retain_val(val);
        let old = match &mut dict.storage {
            DictStorage::Str(map) => dict_set_str(map, read_key_str(key), val),
            DictStorage::Int(map) => map.insert(key, val),
        };
        if let Some(prev) = old {
            dict.release_val(prev);
        }
    }
}

/// RC 字符串键专用写入快路径（编译器 ARC 模式调用）：O(1) 读 header 长度免 strlen/UTF-8 复检 +
/// 单次哈希 + ≤15B 短键内联。
#[no_mangle]
pub extern "C" fn qi_dict_set_rc_str(p: *mut u8, key: i64, val: i64) {
    if p.is_null() {
        return;
    }
    unsafe {
        let dict = &mut *(p as *mut QiDict);
        dict.retain_val(val);
        let old = match &mut dict.storage {
            DictStorage::Str(map) => dict_set_str(map, read_key_rc_str(key), val),
            DictStorage::Int(map) => map.insert(key, val),
        };
        if let Some(prev) = old {
            dict.release_val(prev);
        }
    }
}

/// 按键取值；缺键返回 `default_val`（BORROWED，不 retain）。
#[no_mangle]
pub extern "C" fn qi_dict_get(p: *const u8, key: i64, default_val: i64) -> i64 {
    if p.is_null() {
        return default_val;
    }
    unsafe {
        let dict = &*(p as *const QiDict);
        match &dict.storage {
            DictStorage::Str(map) => map.get(read_key_str(key)).copied().unwrap_or(default_val),
            DictStorage::Int(map) => map.get(&key).copied().unwrap_or(default_val),
        }
    }
}

/// RC 字符串键专用读取快路径（编译器 ARC 模式调用）。
#[no_mangle]
pub extern "C" fn qi_dict_get_rc_str(p: *const u8, key: i64, default_val: i64) -> i64 {
    if p.is_null() {
        return default_val;
    }
    unsafe {
        let dict = &*(p as *const QiDict);
        match &dict.storage {
            DictStorage::Str(map) => map
                .get(read_key_rc_str(key))
                .copied()
                .unwrap_or(default_val),
            DictStorage::Int(map) => map.get(&key).copied().unwrap_or(default_val),
        }
    }
}

/// 按键取字符串值；缺键返回不朽空串 `""`（BORROWED，永不为 null）。
#[no_mangle]
pub extern "C" fn qi_dict_get_str(p: *const u8, key: i64) -> *const u8 {
    let v = qi_dict_get(p, key, 0);
    if v == 0 {
        immortal_empty_str_ptr()
    } else {
        v as usize as *const u8
    }
}

/// RC 字符串键专用字符串值读取快路径。
#[no_mangle]
pub extern "C" fn qi_dict_get_str_rc_str(p: *const u8, key: i64) -> *const u8 {
    let v = qi_dict_get_rc_str(p, key, 0);
    if v == 0 {
        immortal_empty_str_ptr()
    } else {
        v as usize as *const u8
    }
}

/// 判断键是否存在（1=存在，0=不存在）。
#[no_mangle]
pub extern "C" fn qi_dict_has(p: *const u8, key: i64) -> i64 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        let dict = &*(p as *const QiDict);
        let found = match &dict.storage {
            DictStorage::Str(map) => map.contains_key(read_key_str(key)),
            DictStorage::Int(map) => map.contains_key(&key),
        };
        i64::from(found)
    }
}

/// 删除键并释放其 RC 值（返回 1 表示原存在并已删除，0 表示不存在）。
#[no_mangle]
pub extern "C" fn qi_dict_remove(p: *mut u8, key: i64) -> i64 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        let dict = &mut *(p as *mut QiDict);
        let removed = match &mut dict.storage {
            DictStorage::Str(map) => map.remove(read_key_str(key)),
            DictStorage::Int(map) => map.remove(&key),
        };
        if let Some(old) = removed {
            dict.release_val(old);
            1
        } else {
            0
        }
    }
}

/// 字典元素个数。
#[no_mangle]
pub extern "C" fn qi_dict_len(p: *const u8) -> i64 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        let dict = &*(p as *const QiDict);
        match &dict.storage {
            DictStorage::Str(map) => map.len() as i64,
            DictStorage::Int(map) => map.len() as i64,
        }
    }
}

/// 清空全部条目并释放所有 RC 值。
#[no_mangle]
pub extern "C" fn qi_dict_clear(p: *mut u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let dict = &mut *(p as *mut QiDict);
        dict.clear_entries();
    }
}

/// 返回全部键的 OWNED RC 数组 `[len, k0, k1, ...]`（每槽 8 字节，与 Qi 数组布局一致）。
/// 字符串键会分配新的 RC 串写入数组槽，由数组释放函数回收。
#[no_mangle]
pub extern "C" fn qi_dict_keys(p: *const u8) -> *mut u8 {
    let n = qi_dict_len(p).max(0) as usize;
    let arr = qi_obj_alloc(((n + 1) * 8) as i64);
    unsafe {
        let slots = arr as *mut i64;
        *slots = n as i64;
        if !p.is_null() && n > 0 {
            let dict = &*(p as *const QiDict);
            match &dict.storage {
                DictStorage::Str(map) => {
                    for (i, k) in map.keys().enumerate() {
                        let s = rc_cstr_from_str(k.as_str());
                        *slots.add(i + 1) = s as usize as i64;
                    }
                }
                DictStorage::Int(map) => {
                    for (i, k) in map.keys().enumerate() {
                        *slots.add(i + 1) = *k;
                    }
                }
            }
        }
    }
    arr
}

/// 返回全部值的 OWNED RC 数组 `[len, v0, v1, ...]`。
/// 若字典存放 RC 值，每个值槽都会 retain(+1) 归返回数组所有。
#[no_mangle]
pub extern "C" fn qi_dict_values(p: *const u8) -> *mut u8 {
    let n = qi_dict_len(p).max(0) as usize;
    let arr = qi_obj_alloc(((n + 1) * 8) as i64);
    unsafe {
        let slots = arr as *mut i64;
        *slots = n as i64;
        if !p.is_null() && n > 0 {
            let dict = &*(p as *const QiDict);
            let mut idx = 1usize;
            match &dict.storage {
                DictStorage::Str(map) => {
                    for &v in map.values() {
                        dict.retain_val(v);
                        *slots.add(idx) = v;
                        idx += 1;
                    }
                }
                DictStorage::Int(map) => {
                    for &v in map.values() {
                        dict.retain_val(v);
                        *slots.add(idx) = v;
                        idx += 1;
                    }
                }
            }
        }
    }
    arr
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdlib::qi_str::rc_cstr_release;
    use crate::stdlib::rc_obj::{qi_obj_free, rc_live_counts};
    use std::ffi::CString;

    extern "C" fn test_str_dtor(p: *mut u8) {
        rc_cstr_release(p as *mut c_char);
    }

    #[test]
    fn test_dict_str_int_basic_and_zero_leak() {
        let (objs0, strs0, _) = rc_live_counts();
        let d = qi_dict_new(1, 0, std::ptr::null());
        assert_eq!(qi_dict_len(d), 0);

        let k1 = CString::new("张三").unwrap();
        let k2 = CString::new("李四").unwrap();
        qi_dict_set(d, k1.as_ptr() as usize as i64, 95);
        qi_dict_set(d, k2.as_ptr() as usize as i64, 88);
        assert_eq!(qi_dict_len(d), 2);
        assert_eq!(qi_dict_has(d, k1.as_ptr() as usize as i64), 1);
        assert_eq!(qi_dict_get(d, k1.as_ptr() as usize as i64, 0), 95);
        assert_eq!(qi_dict_get(d, k2.as_ptr() as usize as i64, 0), 88);

        // Overwrite existing key
        qi_dict_set(d, k1.as_ptr() as usize as i64, 100);
        assert_eq!(qi_dict_len(d), 2);
        assert_eq!(qi_dict_get(d, k1.as_ptr() as usize as i64, 0), 100);

        // Remove
        assert_eq!(qi_dict_remove(d, k2.as_ptr() as usize as i64), 1);
        assert_eq!(qi_dict_remove(d, k2.as_ptr() as usize as i64), 0);
        assert_eq!(qi_dict_len(d), 1);

        // Keys array
        let keys = qi_dict_keys(d);
        unsafe {
            let slots = keys as *const i64;
            assert_eq!(*slots, 1);
            let s_ptr = *slots.add(1) as usize as *mut c_char;
            assert_eq!(CStr::from_ptr(s_ptr).to_str().unwrap(), "张三");
            rc_cstr_release(s_ptr);
        }
        qi_obj_free(keys);

        qi_dict_release(d);
        let (objs1, strs1, _) = rc_live_counts();
        assert_eq!(objs1, objs0);
        assert_eq!(strs1, strs0);
    }

    #[test]
    fn test_dict_rc_string_values_zero_leak() {
        let (objs0, strs0, _) = rc_live_counts();
        let d = qi_dict_new(0, 1, test_str_dtor as *const c_void);

        let s1 = rc_cstr_from_str("你好");
        let s2 = rc_cstr_from_str("世界");
        qi_dict_set(d, 1, s1 as usize as i64);
        qi_dict_set(d, 2, s2 as usize as i64);
        // Caller releases its owned refs; dict still owns them
        rc_cstr_release(s1);
        rc_cstr_release(s2);

        // Missing key returns immortal ""
        let missing = qi_dict_get_str(d, 999);
        unsafe {
            assert_eq!(
                CStr::from_ptr(missing as *const c_char).to_str().unwrap(),
                ""
            );
        }

        // Overwrite key 1 with new value (releases old "你好")
        let s3 = rc_cstr_from_str("更新");
        qi_dict_set(d, 1, s3 as usize as i64);
        rc_cstr_release(s3);

        // Self-overwrite key 1 with its own borrowed value (safe!)
        let cur = qi_dict_get(d, 1, 0);
        qi_dict_set(d, 1, cur);

        // Retain & double release balance
        qi_dict_retain(d);
        qi_dict_release(d);
        assert_eq!(qi_dict_len(d), 2);

        qi_dict_release(d);
        let (objs1, strs1, _) = rc_live_counts();
        assert_eq!(objs1, objs0);
        assert_eq!(strs1, strs0);
    }
}
