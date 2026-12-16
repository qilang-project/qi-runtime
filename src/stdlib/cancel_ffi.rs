//! Cooperative hierarchical cancellation tokens with optional deadlines.
//!
//! Pure `std` implementation shared by both the native runtime and `wasm32-wasip1`.

use crate::stdlib::qi_str::{rc_cstr_from_str, rc_cstr_from_string};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

struct CancelNode {
    cancelled: AtomicBool,
    deadline: Option<Instant>,
    parent: Option<Arc<CancelNode>>,
    reason: Mutex<String>,
}

impl CancelNode {
    fn new(parent: Option<Arc<CancelNode>>, deadline: Option<Instant>) -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            deadline,
            parent,
            reason: Mutex::new(String::new()),
        })
    }

    fn trigger(&self, reason: &str) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            if let Ok(mut slot) = self.reason.lock() {
                if reason.is_empty() {
                    *slot = "cancelled".to_string();
                } else {
                    *slot = reason.to_string();
                }
            }
        }
    }

    fn is_cancelled(&self) -> bool {
        if self.cancelled.load(Ordering::Acquire) {
            return true;
        }
        if let Some(deadline) = self.deadline {
            if Instant::now() >= deadline {
                return true;
            }
        }
        if let Some(parent) = &self.parent {
            if parent.is_cancelled() {
                return true;
            }
        }
        false
    }

    fn reason(&self) -> String {
        if self.cancelled.load(Ordering::Acquire) {
            if let Ok(slot) = self.reason.lock() {
                if !slot.is_empty() {
                    return slot.clone();
                }
            }
            return "cancelled".to_string();
        }
        if let Some(deadline) = self.deadline {
            if Instant::now() >= deadline {
                return "timeout".to_string();
            }
        }
        if let Some(parent) = &self.parent {
            if parent.is_cancelled() {
                return parent.reason();
            }
        }
        String::new()
    }

    /// Returns `None` if active with no deadline anywhere in the ancestor chain,
    /// `Some(0)` if already cancelled or expired, or `Some(ms)` (`>= 1`) while active.
    fn remaining_ms(&self) -> Option<u64> {
        if self.is_cancelled() {
            return Some(0);
        }
        let now = Instant::now();
        let own = self.deadline.map(|d| {
            let rem = d.saturating_duration_since(now).as_millis() as u64;
            if rem == 0 {
                1
            } else {
                rem
            }
        });
        let inherited = self.parent.as_ref().and_then(|p| p.remaining_ms());
        match (own, inherited) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }
}

type TokenRegistry = Mutex<HashMap<i64, Arc<CancelNode>>>;

fn registry() -> &'static TokenRegistry {
    static REG: OnceLock<TokenRegistry> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);

fn insert_node(node: Arc<CancelNode>) -> i64 {
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut map) = registry().lock() {
        map.insert(handle, node);
        handle
    } else {
        -1
    }
}

fn lookup_node(handle: i64) -> Option<Arc<CancelNode>> {
    if handle <= 0 {
        return None;
    }
    registry().lock().ok()?.get(&handle).cloned()
}

fn deadline_from_ms(timeout_ms: i64) -> Instant {
    let ms = if timeout_ms <= 0 {
        0
    } else {
        timeout_ms as u64
    };
    Instant::now() + Duration::from_millis(ms)
}

/// Rust-side helper for runtime modules (such as `llm_ffi`).
pub fn is_token_cancelled(handle: i64) -> bool {
    lookup_node(handle).is_some_and(|node| node.is_cancelled())
}

/// Rust-side helper returning the cancellation reason (empty if active or invalid).
pub fn token_reason(handle: i64) -> String {
    lookup_node(handle)
        .map(|node| node.reason())
        .unwrap_or_default()
}

/// Rust-side helper returning remaining milliseconds (`None` if no deadline or invalid handle).
pub fn token_remaining_ms(handle: i64) -> Option<u64> {
    lookup_node(handle)?.remaining_ms()
}

/// Create a new root cancellation token. Returns a positive handle.
#[no_mangle]
pub extern "C" fn qi_cancel_new() -> i64 {
    insert_node(CancelNode::new(None, None))
}

/// Create a root cancellation token that auto-cancels after `timeout_ms` milliseconds.
#[no_mangle]
pub extern "C" fn qi_cancel_with_timeout(timeout_ms: i64) -> i64 {
    insert_node(CancelNode::new(None, Some(deadline_from_ms(timeout_ms))))
}

/// Create a child cancellation token linked to `parent_handle` (`0` creates a root token).
#[no_mangle]
pub extern "C" fn qi_cancel_child(parent_handle: i64) -> i64 {
    let parent = if parent_handle == 0 {
        None
    } else {
        match lookup_node(parent_handle) {
            Some(node) => Some(node),
            None => return -1,
        }
    };
    insert_node(CancelNode::new(parent, None))
}

/// Create a child cancellation token with an additional timeout in milliseconds.
#[no_mangle]
pub extern "C" fn qi_cancel_child_with_timeout(parent_handle: i64, timeout_ms: i64) -> i64 {
    let parent = if parent_handle == 0 {
        None
    } else {
        match lookup_node(parent_handle) {
            Some(node) => Some(node),
            None => return -1,
        }
    };
    insert_node(CancelNode::new(parent, Some(deadline_from_ms(timeout_ms))))
}

/// Trigger cancellation on `handle` with an optional UTF-8 `reason`.
/// Returns 1 if the token existed, 0 otherwise.
#[no_mangle]
pub extern "C" fn qi_cancel_trigger(handle: i64, reason: *const c_char) -> i64 {
    let Some(node) = lookup_node(handle) else {
        return 0;
    };
    let text = if reason.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(reason).to_string_lossy().into_owned() }
    };
    node.trigger(&text);
    1
}

/// Returns 1 if the token (or any ancestor / deadline) is cancelled, 0 otherwise.
#[no_mangle]
pub extern "C" fn qi_cancel_is_cancelled(handle: i64) -> i64 {
    if is_token_cancelled(handle) {
        1
    } else {
        0
    }
}

/// Returns the cancellation reason as an RC string, or `""` if still active.
#[no_mangle]
pub extern "C" fn qi_cancel_reason(handle: i64) -> *mut c_char {
    let reason = token_reason(handle);
    if reason.is_empty() {
        rc_cstr_from_str("")
    } else {
        rc_cstr_from_string(reason)
    }
}

/// Returns remaining milliseconds until deadline, `0` if cancelled/expired, or `-1` if unbounded.
#[no_mangle]
pub extern "C" fn qi_cancel_remaining_ms(handle: i64) -> i64 {
    match token_remaining_ms(handle) {
        Some(ms) => ms.min(i64::MAX as u64) as i64,
        None => -1,
    }
}

/// Release a token handle from the registry. Existing children keep an `Arc` to the parent node.
#[no_mangle]
pub extern "C" fn qi_cancel_free(handle: i64) -> i64 {
    if handle <= 0 {
        return 0;
    }
    if let Ok(mut map) = registry().lock() {
        if map.remove(&handle).is_some() {
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::thread;

    #[test]
    fn parent_cancellation_propagates_to_child_only() {
        let parent = qi_cancel_new();
        let child = qi_cancel_child(parent);
        assert_eq!(qi_cancel_is_cancelled(parent), 0);
        assert_eq!(qi_cancel_is_cancelled(child), 0);

        let child_only = qi_cancel_child(parent);
        let r_child = CString::new("child_stop").unwrap();
        assert_eq!(qi_cancel_trigger(child_only, r_child.as_ptr()), 1);
        assert_eq!(qi_cancel_is_cancelled(child_only), 1);
        assert_eq!(qi_cancel_is_cancelled(parent), 0);
        assert_eq!(qi_cancel_is_cancelled(child), 0);

        let r_parent = CString::new("user_abort").unwrap();
        assert_eq!(qi_cancel_trigger(parent, r_parent.as_ptr()), 1);
        assert_eq!(qi_cancel_is_cancelled(parent), 1);
        assert_eq!(qi_cancel_is_cancelled(child), 1);
        assert_eq!(token_reason(child), "user_abort");
        assert_eq!(qi_cancel_remaining_ms(child), 0);

        assert_eq!(qi_cancel_free(parent), 1);
        // Child still observes parent's cancellation after parent handle is freed.
        assert_eq!(qi_cancel_is_cancelled(child), 1);
        assert_eq!(token_reason(child), "user_abort");
        assert_eq!(qi_cancel_free(child), 1);
        assert_eq!(qi_cancel_free(child_only), 1);
    }

    #[test]
    fn timeout_token_expires_and_reports_timeout_reason() {
        let tok = qi_cancel_with_timeout(20);
        assert_eq!(qi_cancel_is_cancelled(tok), 0);
        assert!(qi_cancel_remaining_ms(tok) > 0);
        thread::sleep(Duration::from_millis(35));
        assert_eq!(qi_cancel_is_cancelled(tok), 1);
        assert_eq!(token_reason(tok), "timeout");
        assert_eq!(qi_cancel_remaining_ms(tok), 0);
        assert_eq!(qi_cancel_free(tok), 1);
    }

    #[test]
    fn child_inherits_tighter_parent_deadline() {
        let parent = qi_cancel_with_timeout(50);
        let child = qi_cancel_child_with_timeout(parent, 5_000);
        let rem = qi_cancel_remaining_ms(child);
        assert!(rem > 0 && rem <= 50, "expected <= 50ms, got {rem}");
        assert_eq!(qi_cancel_free(parent), 1);
        assert_eq!(qi_cancel_free(child), 1);
    }

    #[test]
    fn invalid_and_zero_handles_are_safe() {
        assert_eq!(qi_cancel_is_cancelled(0), 0);
        assert_eq!(qi_cancel_is_cancelled(-5), 0);
        assert_eq!(qi_cancel_remaining_ms(0), -1);
        assert_eq!(token_reason(0), "");
        assert_eq!(qi_cancel_free(0), 0);
        assert_eq!(qi_cancel_child(999_999_999), -1);
    }
}
