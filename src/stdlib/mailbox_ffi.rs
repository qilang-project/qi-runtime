//! 邮箱 FFI — 单消费者消息队列 + 定时投递
//!
//! 为「服务端主动推」提供地基（对标 Erlang 进程邮箱 / Phoenix `handle_info`）：
//! 一个长期循环（比如一条 WebSocket 连接）持有一个邮箱，任何线程都可以往里投消息，
//! 循环在等客户端事件的间隙把邮箱抽干、按自己的节奏处理。
//!
//! 为什么放运行时而不是用 JSON 句柄 + 同步锁在 qi 里拼：
//!   **生命周期**。定时器醒来时那条连接可能早断了。qi 侧无论怎么写，都存在
//!   「检查邮箱还活着」和「往邮箱里写」之间的窗口。这里句柄单调递增、永不复用，
//!   关闭就是从池里摘掉，迟到的投递查不到句柄直接返回 0 —— 没有窗口，也不泄漏。
//!
//! 消息形如 (名字, 载荷)，取出时序列化成 `{"m":"名字","p":"载荷"}`，
//! 载荷**当字符串**放（不是嵌套 JSON），所以载荷是什么文本都不会破坏这一层。

#![allow(non_snake_case)]

use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 单个邮箱能积压的消息上限。
///
/// 满了之后**拒收新消息**（投递返回 0），而不是丢最老的：邮箱堆积说明消费方卡住了，
/// 静默丢消息只会把问题挪到更难查的地方，让投递方自己知道推不进去。
const MAILBOX_LIMIT: usize = 4096;

struct Mailbox {
    queue: Mutex<VecDeque<(String, String)>>,
}

/// 句柄从 900000 起，和 WS(1000+)/TCP 句柄错开，混用时一眼能看出是谁。
static HANDLE_COUNTER: AtomicI64 = AtomicI64::new(900_000);
static MAILBOX_POOL: OnceLock<Mutex<HashMap<i64, Arc<Mailbox>>>> = OnceLock::new();

fn get_mailbox_pool() -> &'static Mutex<HashMap<i64, Arc<Mailbox>>> {
    MAILBOX_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 池里存活的邮箱数（给 进程统计 用）
pub fn live_mailbox_count() -> i64 {
    get_mailbox_pool()
        .lock()
        .map(|m| m.len() as i64)
        .unwrap_or(0)
}

fn get_mailbox(handle: i64) -> Option<Arc<Mailbox>> {
    get_mailbox_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .cloned()
}

fn read_c_str(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p).to_string_lossy().to_string() }
}

/// 新建一个邮箱，返回句柄（永不复用）。
#[no_mangle]
pub extern "C" fn qi_mailbox_create() -> i64 {
    let handle = HANDLE_COUNTER.fetch_add(1, Ordering::SeqCst);
    get_mailbox_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            handle,
            Arc::new(Mailbox {
                queue: Mutex::new(VecDeque::new()),
            }),
        );
    handle
}

/// 投递一条消息。返回 1 成功；邮箱已关闭或积压满了返回 0。
#[no_mangle]
pub extern "C" fn qi_mailbox_post(
    handle: i64,
    ident_name: *const c_char,
    payload: *const c_char,
) -> i64 {
    let Some(mb) = get_mailbox(handle) else {
        return 0;
    };
    let mut queue = mb.queue.lock().unwrap_or_else(|e| e.into_inner());
    if queue.len() >= MAILBOX_LIMIT {
        return 0;
    }
    queue.push_back((read_c_str(ident_name), read_c_str(payload)));
    1
}

/// 取出最早的一条消息，序列化成 `{"m":名字,"p":载荷}`。
/// 邮箱空或已关闭返回空串 —— 空串不是合法消息，调用方据此判断「没了」。
#[no_mangle]
pub extern "C" fn qi_mailbox_take(handle: i64) -> *mut c_char {
    let Some(mb) = get_mailbox(handle) else {
        return crate::stdlib::qi_str::rc_cstr_from_str("");
    };
    let popped = {
        let mut queue = mb.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.pop_front()
    };
    match popped {
        Some((ident_name, payload)) => {
            let text = serde_json::json!({ "m": ident_name, "p": payload }).to_string();
            crate::stdlib::qi_str::rc_cstr_from_string(text)
        }
        None => crate::stdlib::qi_str::rc_cstr_from_str(""),
    }
}

/// 当前积压条数（已关闭的邮箱返回 0）
#[no_mangle]
pub extern "C" fn qi_mailbox_count(handle: i64) -> i64 {
    match get_mailbox(handle) {
        Some(mb) => mb.queue.lock().unwrap_or_else(|e| e.into_inner()).len() as i64,
        None => 0,
    }
}

/// 关闭邮箱：从池里摘掉，未取的消息一并丢弃。
///
/// 之后所有投递（含已经排好队的定时投递）都会返回 0 —— 句柄单调递增不复用，
/// 所以迟到的投递绝不会误伤后来新建的邮箱。
#[no_mangle]
pub extern "C" fn qi_mailbox_close(handle: i64) -> i64 {
    match get_mailbox_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&handle)
    {
        Some(_) => 1,
        None => 0,
    }
}

// ── 定时投递 ────────────────────────────────────────────────────────────
//
// 全进程**一根**定时线程 + 一个最小堆。不给每个定时器起线程/协程：
// 一个每秒 tick 的时钟页面开 100 个连接就是 100 根线程在睡觉，
// 而这里始终是 1 根，睡到最近一个到期时刻醒一次。

struct TimerEntry {
    deadline: Instant,
    seq: u64, // 同一时刻到期时保持投递顺序（Instant 相同时按先来后到）
    Mailbox: i64,
    ident_name: String,
    payload: String,
}

impl PartialEq for TimerEntry {
    fn eq(&self, alt: &Self) -> bool {
        self.deadline == alt.deadline && self.seq == alt.seq
    }
}
impl Eq for TimerEntry {}
impl Ord for TimerEntry {
    fn cmp(&self, alt: &Self) -> std::cmp::Ordering {
        // BinaryHeap 是大顶堆，这里反过来 → 堆顶是最早到期的
        alt.deadline
            .cmp(&self.deadline)
            .then_with(|| alt.seq.cmp(&self.seq))
    }
}
impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, alt: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(alt))
    }
}

struct TimerWheel {
    heap: Mutex<BinaryHeap<TimerEntry>>,
    has_work: Condvar,
}

static TIMER_INSTANCE: OnceLock<Arc<TimerWheel>> = OnceLock::new();
static TIMER_SEQ: AtomicI64 = AtomicI64::new(0);

fn get_timer() -> &'static Arc<TimerWheel> {
    TIMER_INSTANCE.get_or_init(|| {
        let it = Arc::new(TimerWheel {
            heap: Mutex::new(BinaryHeap::new()),
            has_work: Condvar::new(),
        });
        let for_thread = Arc::clone(&it);
        std::thread::Builder::new()
            .name("qi-邮箱定时".to_string())
            .spawn(move || timer_loop(for_thread))
            .ok();
        it
    })
}

fn timer_loop(it: Arc<TimerWheel>) {
    let mut heap = it.heap.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let now = Instant::now();
        if heap.peek().is_some_and(|top| top.deadline <= now) {
            // 到期了：出堆，**在锁外投递**（投递要拿邮箱池锁，别嵌套持锁）
            let item = heap.pop().expect("刚 peek 到，必有");
            drop(heap);
            let ident_name = std::ffi::CString::new(item.ident_name).unwrap_or_default();
            let payload = std::ffi::CString::new(item.payload).unwrap_or_default();
            qi_mailbox_post(item.Mailbox, ident_name.as_ptr(), payload.as_ptr());
            heap = it.heap.lock().unwrap_or_else(|e| e.into_inner());
            continue;
        }
        // 堆空 → 一直睡到有人加定时器；否则睡到最近一个到期时刻
        let wait_dur = heap.peek().map(|top| top.deadline - now);
        heap = match wait_dur {
            Some(duration) => {
                let (lock_guard, _) = it
                    .has_work
                    .wait_timeout(heap, duration)
                    .unwrap_or_else(|e| e.into_inner());
                lock_guard
            }
            None => it.has_work.wait(heap).unwrap_or_else(|e| e.into_inner()),
        };
    }
}

/// 延迟 delay_ms 毫秒后往邮箱投一条消息（对标 `Process.send_after`）。
///
/// 返回 1 表示已排期。**排期成功不等于一定送到**：到期时邮箱可能已经关了
/// （连接断了），那时这条消息直接丢弃 —— 这正是我们要的语义。
#[no_mangle]
pub extern "C" fn qi_mailbox_post_after(
    handle: i64,
    delay_ms: i64,
    ident_name: *const c_char,
    payload: *const c_char,
) -> i64 {
    let it = get_timer();
    let item = TimerEntry {
        deadline: Instant::now() + Duration::from_millis(delay_ms.max(0) as u64),
        seq: TIMER_SEQ.fetch_add(1, Ordering::SeqCst) as u64,
        Mailbox: handle,
        ident_name: read_c_str(ident_name),
        payload: read_c_str(payload),
    };
    {
        let mut heap = it.heap.lock().unwrap_or_else(|e| e.into_inner());
        heap.push(item);
    }
    // 新排的可能比当前等待时限更早，叫醒定时线程重算
    it.has_work.notify_one();
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn push(handle: i64, nm: &str, load_val: &str) -> i64 {
        let n = CString::new(nm).unwrap();
        let p = CString::new(load_val).unwrap();
        qi_mailbox_post(handle, n.as_ptr(), p.as_ptr())
    }

    fn pop(handle: i64) -> String {
        let p = qi_mailbox_take(handle);
        unsafe { CStr::from_ptr(p).to_string_lossy().to_string() }
    }

    #[test]
    fn test_fifo() {
        let mb = qi_mailbox_create();
        assert_eq!(push(mb, "一", "{}"), 1);
        assert_eq!(push(mb, "二", "{}"), 1);
        assert_eq!(qi_mailbox_count(mb), 2);
        assert!(pop(mb).contains("\"一\""));
        assert!(pop(mb).contains("\"二\""));
        assert_eq!(pop(mb), "");
        qi_mailbox_close(mb);
    }

    #[test]
    fn test_payload_quotes_preserved() {
        let mb = qi_mailbox_create();
        push(mb, "回答", r#"{"文本":"他说\"好\""}"#);
        let text = pop(mb);
        let val: serde_json::Value = serde_json::from_str(&text).expect("必须是合法 JSON");
        assert_eq!(val["m"], "回答");
        assert_eq!(val["p"], r#"{"文本":"他说\"好\""}"#);
        qi_mailbox_close(mb);
    }

    #[test]
    fn test_send_after_close_fails() {
        let mb = qi_mailbox_create();
        assert_eq!(qi_mailbox_close(mb), 1);
        assert_eq!(push(mb, "迟到的定时器", "{}"), 0);
        assert_eq!(pop(mb), "");
        assert_eq!(qi_mailbox_count(mb), 0);
    }

    #[test]
    fn test_handle_not_reused() {
        let lhs = qi_mailbox_create();
        qi_mailbox_close(lhs);
        let rhs = qi_mailbox_create();
        assert_ne!(lhs, rhs, "复用句柄会让迟到的投递打进别人的邮箱");
    }

    #[test]
    fn test_full_rejects_new() {
        let mb = qi_mailbox_create();
        for i in 0..MAILBOX_LIMIT {
            assert_eq!(push(mb, &format!("第{i}"), "{}"), 1);
        }
        assert_eq!(push(mb, "溢出", "{}"), 0);
        assert!(pop(mb).contains("第0"), "最老的那条要还在");
        qi_mailbox_close(mb);
    }

    #[test]
    fn test_timed_delivery_order() {
        let mb = qi_mailbox_create();
        let slow_name = CString::new("慢").unwrap();
        let fast_name = CString::new("快").unwrap();
        let empty = CString::new("{}").unwrap();
        qi_mailbox_post_after(mb, 120, slow_name.as_ptr(), empty.as_ptr());
        qi_mailbox_post_after(mb, 10, fast_name.as_ptr(), empty.as_ptr());
        std::thread::sleep(Duration::from_millis(300));
        assert!(pop(mb).contains("快"), "后排但更早到期的要先出来");
        assert!(pop(mb).contains("慢"));
        qi_mailbox_close(mb);
    }

    #[test]
    fn test_timer_drops_closed_mailbox() {
        let mb = qi_mailbox_create();
        let nm = CString::new("tick").unwrap();
        let empty = CString::new("{}").unwrap();
        qi_mailbox_post_after(mb, 30, nm.as_ptr(), empty.as_ptr());
        qi_mailbox_close(mb);
        std::thread::sleep(Duration::from_millis(120)); // 没崩就算过
    }
}
