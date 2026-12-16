//! WebSocket 模块 FFI 接口
//!
//! 为 Qi 语言提供 WebSocket 协议支持

#![allow(non_snake_case)]

use std::collections::HashMap;
use std::ffi::CStr;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::raw::c_char;
use std::sync::{Arc, Mutex};

use std::sync::OnceLock;

// WebSocket 连接池：值是 Arc<WebSocketConnection>——取用时克隆 Arc、立刻释放池锁，
// 阻塞 recv 与并发 send 全在池锁外做。
static WS_CONN_POOL: OnceLock<Mutex<HashMap<i64, Arc<WebSocketConnection>>>> = OnceLock::new();
static WS_HANDLE_COUNTER: OnceLock<Mutex<i64>> = OnceLock::new();

fn get_ws_pool() -> &'static Mutex<HashMap<i64, Arc<WebSocketConnection>>> {
    WS_CONN_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取句柄对应连接的 Arc 克隆，池锁只握住查表这一瞬间。
fn get_ws(handle: i64) -> Option<Arc<WebSocketConnection>> {
    get_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .cloned()
}

/// 从池里摘掉一个句柄（连接已经断了，别留着攥 fd）
fn remove_ws(handle: i64) {
    get_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&handle);
}

fn get_ws_handle_counter() -> &'static Mutex<i64> {
    WS_HANDLE_COUNTER.get_or_init(|| Mutex::new(1000)) // 从 1000 开始避免与 TCP 句柄冲突
}

/// WebSocket 操作码
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WebSocketOpcode {
    Continuation = 0x0,
    Text = 0x1,
    Binary = 0x2,
    Close = 0x8,
    Ping = 0x9,
    Pong = 0xA,
}

impl WebSocketOpcode {
    fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x0 => Some(WebSocketOpcode::Continuation),
            0x1 => Some(WebSocketOpcode::Text),
            0x2 => Some(WebSocketOpcode::Binary),
            0x8 => Some(WebSocketOpcode::Close),
            0x9 => Some(WebSocketOpcode::Ping),
            0xA => Some(WebSocketOpcode::Pong),
            _ => None,
        }
    }
}

/// WebSocket 帧
#[derive(Debug)]
pub struct WebSocketFrame {
    pub fin: bool,
    pub opcode: WebSocketOpcode,
    pub payload: Vec<u8>,
}

/// WebSocket 连接状态。
///
/// 池里以 `Arc<WebSocketConnection>` 共享：任一 FFI 只在克隆 Arc 时短暂持池锁，
/// 阻塞 IO（recv）在池锁外做——不再冻结整个 WS 池（这是「广播能否推给正 park
/// 在 recv 的连接」的命门，与 TCP/UDP 池的 Arc 修复同源）。
///
/// 读写用 `&TcpStream` 各走各的（socket 支持读写并发）：
///   - recv 不加锁（只有本连接的循环在读），所以它 park 在 read 时不挡任何写；
///   - send 用 send_lock 串行化（防多个广播线程往同一连接写导致帧交错），
///     且 send_lock 与 recv 无关 → 广播 push 到正在 recv 的连接立即成功，无需心跳。
/// 传输层：明文 TCP 或 TLS。
///
/// 明文那支保持原样（`&TcpStream` 收发互不阻塞），TLS 那支把并发纪律
/// 挪进 tls_client（阻塞读不持状态机锁）—— 两支都满足
/// 「recv 阻塞时可并发 send」，上层逻辑一行不用分情况。
pub enum Transport {
    Plain(TcpStream),
    Encrypted(Box<crate::io::tls_client::TlsClientStream>),
}

impl Transport {
    /// 握手期用：写完整一段（此时还没有并发，两支都直写）
    fn handshake_write(&self, data: &[u8]) -> Result<(), std::io::Error> {
        match self {
            Transport::Plain(s) => {
                let mut writer = s;
                writer.write_all(data)?;
                writer.flush()
            }
            Transport::Encrypted(t) => t.send(data),
        }
    }

    /// 握手期用：阻塞读一批字节追加进 出，返回追加了多少
    fn handshake_read(&self, out: &mut Vec<u8>) -> Result<usize, std::io::Error> {
        match self {
            Transport::Plain(s) => {
                let mut chunk = [0u8; 1024];
                let n = (&mut &*s).read(&mut chunk)?;
                out.extend_from_slice(&chunk[..n]);
                Ok(n)
            }
            Transport::Encrypted(t) => t.pump(out, None),
        }
    }
}

pub struct WebSocketConnection {
    transport: Transport,
    is_server: bool, // true = 服务器端, false = 客户端
    is_connected: std::sync::atomic::AtomicBool,
    send_lock: Mutex<()>,
    /// 握手响应之后、被同一次 read 顺带读进来的字节。
    ///
    /// 客户端连上后服务端常常「101 响应」和「第一帧」挨着发，TCP 会把它们合进
    /// 同一个报文段。握手那次 read 是按缓冲区大小读的，会把第一帧一起吃掉；
    /// 不留着的话 recv_frame 就永远在等一个已经被丢掉的帧 —— 表现为连上了却
    /// 收不到任何东西，且时有时无（取决于两次写有没有被合包）。
    prefetch: Mutex<Vec<u8>>,
}

impl WebSocketConnection {
    /// 从已升级的 TCP 连接创建 WebSocket 连接
    pub fn from_upgraded_stream(stream: TcpStream, is_server: bool) -> Self {
        Self::from_upgraded_stream_with_pending(stream, is_server, Vec::new())
    }

    /// 带「握手时多读到的字节」创建（见 预读 字段说明）
    pub fn from_upgraded_stream_with_pending(
        stream: TcpStream,
        is_server: bool,
        pending: Vec<u8>,
    ) -> Self {
        Self::from_transport(Transport::Plain(stream), is_server, pending)
    }

    /// 通用构造：明文或 TLS 都走这儿
    pub fn from_transport(transport_val: Transport, is_server: bool, pending: Vec<u8>) -> Self {
        WebSocketConnection {
            transport: transport_val,
            is_server,
            is_connected: std::sync::atomic::AtomicBool::new(true),
            send_lock: Mutex::new(()),
            prefetch: Mutex::new(pending),
        }
    }

    /// 读满 buf：先把 预读 里剩的用掉，不够再从 socket 读
    fn read_exact_buf(&self, buf: &mut [u8]) -> Result<(), std::io::Error> {
        let mut filled = 0usize;
        {
            let mut rem = self.prefetch.lock().unwrap_or_else(|e| e.into_inner());
            if !rem.is_empty() {
                filled = rem.len().min(buf.len());
                buf[..filled].copy_from_slice(&rem[..filled]);
                rem.drain(..filled);
            }
        }
        if filled < buf.len() {
            match &self.transport {
                Transport::Plain(s) => {
                    let mut reader = s;
                    reader.read_exact(&mut buf[filled..])?;
                }
                // TLS 收不到「正好 n 字节」这种粒度：解密是按记录来的，一次泵出
                // 的明文可能多于也可能少于所需。多的存回 预读，少的接着泵。
                Transport::Encrypted(t) => {
                    let mut plaintext: Vec<u8> = Vec::new();
                    while plaintext.len() < buf.len() - filled {
                        t.pump(&mut plaintext, None)?;
                    }
                    let needed = buf.len() - filled;
                    buf[filled..].copy_from_slice(&plaintext[..needed]);
                    if plaintext.len() > needed {
                        let mut rem = self.prefetch.lock().unwrap_or_else(|e| e.into_inner());
                        // 追加在**末尾**：预读里原有的字节比这批更早到
                        rem.extend_from_slice(&plaintext[needed..]);
                    }
                }
            }
        }
        Ok(())
    }

    /// 等一帧数据最多 毫秒 毫秒：有数据可读返回 Ok(true)，超时 Ok(false)，对端断开 Err。
    ///
    /// 手法是「探一个字节再塞回去」：带超时读 1 字节，读到就 push 进 预读 头部，
    /// 随后正常的 recv_frame 会先吃 预读、再从 socket 接着读，帧边界丝毫不受影响。
    /// 不能直接给整个 recv_frame 设超时 —— 那样超时可能落在帧头和 payload 之间，
    /// 半个帧留在缓冲区里，后面每一帧都错位。
    ///
    /// 超时只在这一个字节上生效，读到之后立刻清掉，所以 recv_frame 仍是纯阻塞的。
    fn wait_readable(&self, millis: u64) -> Result<bool, std::io::Error> {
        {
            let rem = self.prefetch.lock().unwrap_or_else(|e| e.into_inner());
            if !rem.is_empty() {
                return Ok(true);
            }
        }
        // TLS：没有「探一个字节」这回事（最小单位是一条 TLS 记录），改成带截止时间泵。
        //
        // ⚠ **泵一次拿到 0 明文 ≠ 没数据**。一条 TLS 记录可能跨多次 socket 读，
        // 只收到半条时解不出任何明文。这里必须接着泵到**真的超时**为止 ——
        // 把第一次的 0 当成超时返回 false，上层 接收文本超时 就会返回空串，
        // 调用方按「对端断了」处理。小帧一次读完记录看不出问题，几十 KB 的帧
        // 必然中途「读断」：wss 上收得到小文本帧、一遇到音频帧就断，正是这个。
        if let Transport::Encrypted(t) = &self.transport {
            let cutoff =
                std::time::Instant::now() + std::time::Duration::from_millis(millis.max(1));
            loop {
                let remainder = cutoff.saturating_duration_since(std::time::Instant::now());
                if remainder.is_zero() {
                    return Ok(false);
                }
                let mut plaintext: Vec<u8> = Vec::new();
                match t.pump(&mut plaintext, Some(remainder)) {
                    Ok(_) => {
                        if plaintext.is_empty() {
                            continue; // 只收到半条记录，还没到截止时间，接着等
                        }
                        let mut rem = self.prefetch.lock().unwrap_or_else(|e| e.into_inner());
                        rem.extend_from_slice(&plaintext);
                        return Ok(true);
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        return Ok(false);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        let plain_stream = match &self.transport {
            Transport::Plain(s) => s,
            Transport::Encrypted(_) => unreachable!("上面已提前返回"),
        };
        plain_stream.set_read_timeout(Some(std::time::Duration::from_millis(millis.max(1))))?;
        let mut one_byte = [0u8; 1];
        let result = (&mut &*plain_stream).read(&mut one_byte);
        let _ = plain_stream.set_read_timeout(None);
        match result {
            Ok(0) => Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "对端已关闭",
            )),
            Ok(_) => {
                let mut rem = self.prefetch.lock().unwrap_or_else(|e| e.into_inner());
                rem.insert(0, one_byte[0]);
                Ok(true)
            }
            // Unix 上超时是 WouldBlock，Windows 上是 TimedOut
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// 发送 WebSocket 帧（&self：可并发；send_lock 串行化写、防帧交错）
    pub fn send_frame(
        &self,
        opcode: WebSocketOpcode,
        payload: &[u8],
    ) -> Result<(), std::io::Error> {
        let mut frame = Vec::new();

        // 第一字节: FIN + opcode
        frame.push(0x80 | (opcode as u8));

        // 第二字节及后续: 长度 + mask bit
        let mask_bit = if self.is_server { 0x00 } else { 0x80 }; // 客户端发送需要 mask

        if payload.len() < 126 {
            frame.push(mask_bit | (payload.len() as u8));
        } else if payload.len() < 65536 {
            frame.push(mask_bit | 126);
            frame.push((payload.len() >> 8) as u8);
            frame.push(payload.len() as u8);
        } else {
            frame.push(mask_bit | 127);
            for i in (0..8).rev() {
                frame.push((payload.len() >> (i * 8)) as u8);
            }
        }

        // 如果是客户端，添加 mask key 并 mask 数据
        if !self.is_server {
            let mask_key: [u8; 4] = rand_mask_key();
            frame.extend_from_slice(&mask_key);

            for (i, byte) in payload.iter().enumerate() {
                frame.push(byte ^ mask_key[i % 4]);
            }
        } else {
            frame.extend_from_slice(payload);
        }

        // send_lock 只护「写」这一段，防并发广播帧交错；不挡 recv。
        let _send_guard = self.send_lock.lock().unwrap_or_else(|e| e.into_inner());
        match &self.transport {
            Transport::Plain(s) => {
                let mut writer = s;
                writer.write_all(&frame)?;
                writer.flush()?;
            }
            Transport::Encrypted(t) => t.send(&frame)?,
        }
        Ok(())
    }

    /// 接收 WebSocket 帧（&self：用 &TcpStream 读，不加锁、不挡并发写）
    pub fn recv_frame(&self) -> Result<WebSocketFrame, std::io::Error> {
        let mut header = [0u8; 2];
        self.read_exact_buf(&mut header)?;

        let fin = (header[0] & 0x80) != 0;
        let opcode = WebSocketOpcode::from_u8(header[0] & 0x0F).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "Invalid opcode")
        })?;

        let masked = (header[1] & 0x80) != 0;
        let mut payload_len = (header[1] & 0x7F) as u64;

        // 读取扩展长度
        if payload_len == 126 {
            let mut ext_len = [0u8; 2];
            self.read_exact_buf(&mut ext_len)?;
            payload_len = u16::from_be_bytes(ext_len) as u64;
        } else if payload_len == 127 {
            let mut ext_len = [0u8; 8];
            self.read_exact_buf(&mut ext_len)?;
            payload_len = u64::from_be_bytes(ext_len);
        }

        // 读取 mask key（如果存在）
        let mask_key = if masked {
            let mut key = [0u8; 4];
            self.read_exact_buf(&mut key)?;
            Some(key)
        } else {
            None
        };

        // 读取 payload
        let mut payload = vec![0u8; payload_len as usize];
        self.read_exact_buf(&mut payload)?;

        // 如果有 mask，解码
        if let Some(key) = mask_key {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= key[i % 4];
            }
        }

        Ok(WebSocketFrame {
            fin,
            opcode,
            payload,
        })
    }

    /// 发送文本消息
    pub fn send_text(&self, text: &str) -> Result<(), std::io::Error> {
        self.send_frame(WebSocketOpcode::Text, text.as_bytes())
    }

    /// 发送二进制消息
    pub fn send_binary(&self, data: &[u8]) -> Result<(), std::io::Error> {
        self.send_frame(WebSocketOpcode::Binary, data)
    }

    /// 发送 ping
    pub fn send_ping(&self, data: &[u8]) -> Result<(), std::io::Error> {
        self.send_frame(WebSocketOpcode::Ping, data)
    }

    /// 发送 pong
    pub fn send_pong(&self, data: &[u8]) -> Result<(), std::io::Error> {
        self.send_frame(WebSocketOpcode::Pong, data)
    }

    /// 发送关闭帧
    pub fn send_close(&self, code: u16, reason: &str) -> Result<(), std::io::Error> {
        let mut payload = Vec::new();
        payload.push((code >> 8) as u8);
        payload.push(code as u8);
        payload.extend_from_slice(reason.as_bytes());
        self.send_frame(WebSocketOpcode::Close, &payload)?;
        self.is_connected
            .store(false, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// 是否仍连接（原子读）
    pub fn is_connected(&self) -> bool {
        self.is_connected.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 标记断开（原子写）
    pub fn mark_disconnected(&self) {
        self.is_connected
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// 真正切断 socket（双向 shutdown），并标记断开。
    ///
    /// 光发 Close 帧不够：对端多半正阻塞在 read 上，只有 FIN 才能让那个 read
    /// 立刻返回。只靠 Arc drop 也不行 —— 别的线程可能还持有克隆（服务端就是
    /// 「TCP 池一份 + WS 池一份」），于是 fd 卡在 CLOSED 不回收、对端的连接
    /// 循环永远醒不过来，几个连接就把服务端占满。
    pub fn disconnect(&self) {
        self.mark_disconnected();
        match &self.transport {
            Transport::Plain(s) => {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            // TLS 先发 close_notify 再断，让对端知道是正常收尾而不是被截断
            Transport::Encrypted(t) => t.close(),
        }
    }
}

/// HTTP 头结束位置（\r\n\r\n 之后第一个字节的下标）；没读全返回 None
fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

/// 生成随机 mask key
fn rand_mask_key() -> [u8; 4] {
    use rand::Rng;
    let mut key = [0u8; 4];
    rand::rng().fill_bytes(&mut key);
    key
}

/// 计算 WebSocket Accept Key (使用 SHA-1)
fn compute_accept_key(client_key: &str) -> String {
    use sha1::{Digest, Sha1};

    const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    let mut hasher = Sha1::new();
    hasher.update(client_key.trim());
    hasher.update(GUID);
    let result = hasher.finalize();
    base64_encode(&result)
}

/// Base64 编码
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();

    for chunk in data.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;

        result.push(ALPHABET[b0 >> 2] as char);
        result.push(ALPHABET[((b0 & 0x03) << 4) | (b1 >> 4)] as char);

        if chunk.len() > 1 {
            result.push(ALPHABET[((b1 & 0x0F) << 2) | (b2 >> 6)] as char);
        } else {
            result.push('=');
        }

        if chunk.len() > 2 {
            result.push(ALPHABET[b2 & 0x3F] as char);
        } else {
            result.push('=');
        }
    }

    result
}

// ============================================================================
// FFI 函数
// ============================================================================

/// 服务器端: 处理 WebSocket 升级请求
/// 检查请求是否为 WebSocket 升级请求
/// 返回 1 = 是 WebSocket 升级请求, 0 = 不是
#[no_mangle]
pub extern "C" fn qi_websocket_is_upgrade_request(request_headers: *const c_char) -> i64 {
    if request_headers.is_null() {
        return 0;
    }

    let headers = unsafe { CStr::from_ptr(request_headers).to_string_lossy() };
    let headers_lower = headers.to_lowercase();

    if headers_lower.contains("upgrade: websocket")
        && headers_lower.contains("connection:")
        && headers_lower.contains("upgrade")
    {
        1
    } else {
        0
    }
}

/// 服务器端: 从请求中提取 WebSocket Key
/// 返回 key 字符串（需释放）
#[no_mangle]
pub extern "C" fn qi_websocket_get_client_key(request_headers: *const c_char) -> *mut c_char {
    if request_headers.is_null() {
        return crate::stdlib::qi_str::rc_cstr_from_str("");
    }

    let headers = unsafe { CStr::from_ptr(request_headers).to_string_lossy() };

    for line in headers.lines() {
        let line_lower = line.to_lowercase();
        if line_lower.starts_with("sec-websocket-key:") {
            let key = line[18..].trim();
            return crate::stdlib::qi_str::rc_cstr_from_str(key);
        }
    }

    crate::stdlib::qi_str::rc_cstr_from_str("")
}

/// 服务器端: 生成 WebSocket 升级响应
/// 返回 HTTP 响应字符串（需释放）
#[no_mangle]
pub extern "C" fn qi_websocket_create_upgrade_response(client_key: *const c_char) -> *mut c_char {
    if client_key.is_null() {
        return crate::stdlib::qi_str::rc_cstr_from_str("");
    }

    let key = unsafe { CStr::from_ptr(client_key).to_string_lossy() };
    let accept_key = compute_accept_key(&key);

    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\r\n",
        accept_key
    );

    crate::stdlib::qi_str::rc_cstr_from_string(response)
}

/// 服务器端: 接受 WebSocket 连接
/// 在已有的 TCP 服务器上接受连接并自动完成 WebSocket 握手
/// server_handle: TCP 服务器句柄
/// 返回 WebSocket 句柄 (>0 成功, <0 失败)
#[no_mangle]
pub extern "C" fn qi_websocket_accept(host: *const c_char, port: u16) -> i64 {
    if host.is_null() {
        return -1;
    }

    let host_str = unsafe { CStr::from_ptr(host).to_string_lossy() };
    let addr = format!("{}:{}", host_str, port);

    // 创建 TCP 监听器
    let listener = match std::net::TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(_) => return -2,
    };

    // 接受连接
    let (mut stream, _) = match listener.accept() {
        Ok(conn) => conn,
        Err(_) => return -3,
    };

    // 读取 HTTP 请求
    let mut request = vec![0u8; 4096];
    let n = match stream.read(&mut request) {
        Ok(n) => n,
        Err(_) => return -4,
    };

    let request_str = String::from_utf8_lossy(&request[..n]);

    // 检查是否是 WebSocket 升级请求
    if !request_str.to_lowercase().contains("upgrade: websocket") {
        return -5;
    }

    // 提取 Sec-WebSocket-Key
    let mut client_key = String::new();
    for line in request_str.lines() {
        if line.to_lowercase().starts_with("sec-websocket-key:") {
            client_key = line[18..].trim().to_string();
            break;
        }
    }

    if client_key.is_empty() {
        return -6;
    }

    // 计算 Accept Key 并发送响应
    let accept_key = compute_accept_key(&client_key);
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\r\n",
        accept_key
    );

    if stream.write_all(response.as_bytes()).is_err() {
        return -7;
    }

    // 创建 WebSocket 连接
    let ws_conn = WebSocketConnection::from_upgraded_stream(stream, true);

    let mut handle_counter = get_ws_handle_counter().lock().unwrap();
    *handle_counter += 1;
    let handle = *handle_counter;

    get_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle, Arc::new(ws_conn));

    handle
}

/// 服务器端: 从已存在的 TcpStream 升级为 WebSocket
/// 这个函数用于在 HTTP 请求已被读取后升级连接
#[no_mangle]
pub extern "C" fn qi_websocket_upgrade_connection(
    host: *const c_char,
    port: u16,
    client_key: *const c_char,
) -> i64 {
    if host.is_null() || client_key.is_null() {
        return -1;
    }

    let host_str = unsafe { CStr::from_ptr(host).to_string_lossy() };
    let key_str = unsafe { CStr::from_ptr(client_key).to_string_lossy() };
    let addr = format!("{}:{}", host_str, port);

    // 连接到指定地址（用于测试目的）
    let mut stream = match TcpStream::connect(&addr) {
        Ok(s) => s,
        Err(_) => return -2,
    };

    // 计算 Accept Key 并发送响应
    let accept_key = compute_accept_key(&key_str);
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\r\n",
        accept_key
    );

    if stream.write_all(response.as_bytes()).is_err() {
        return -3;
    }

    // 创建 WebSocket 连接
    let ws_conn = WebSocketConnection::from_upgraded_stream(stream, true);

    let mut handle_counter = get_ws_handle_counter().lock().unwrap();
    *handle_counter += 1;
    let handle = *handle_counter;

    get_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle, Arc::new(ws_conn));

    handle
}

/// 客户端: 连接到 WebSocket 服务器
/// 返回 WebSocket 句柄 (>0 成功, <0 失败)
#[no_mangle]
pub extern "C" fn qi_websocket_connect(url: *const c_char) -> i64 {
    connect_inner(url, std::ptr::null())
}

/// 带自定义请求头连接（头是 JSON 对象：{"Authorization":"Bearer …"}）。
///
/// **实时语音、MCP over wss 这类端点全靠握手头鉴权** —— 浏览器设不了自定义头，
/// 所以它们的官方前端方案是走后端中继；而我们就是那个后端，必须能设。
#[no_mangle]
pub extern "C" fn qi_websocket_connect_headers(
    url: *const c_char,
    headers_json: *const c_char,
) -> i64 {
    connect_inner(url, headers_json)
}

fn connect_inner(url: *const c_char, headers_json: *const c_char) -> i64 {
    if url.is_null() {
        return -1;
    }

    let url_str = unsafe { CStr::from_ptr(url).to_string_lossy() };

    // 解析 URL: ws://host:port/path or wss://host:port/path
    let (host, port, path) = match parse_websocket_url(&url_str) {
        Some(parsed) => parsed,
        None => return -2,
    };
    let use_tls = url_str.trim().starts_with("wss://");

    // 连接到服务器
    let addr = format!("{}:{}", host, port);
    let stream = match TcpStream::connect(&addr) {
        Ok(s) => s,
        Err(_) => return -3,
    };

    // wss:// 先把 TLS 谈好，之后 WebSocket 握手是在密文通道里跑的
    let transport_val = if use_tls {
        match crate::io::tls_client::TlsClientStream::handshake(stream, &host) {
            Ok(t) => Transport::Encrypted(Box::new(t)),
            Err(_) => return -7,
        }
    } else {
        Transport::Plain(stream)
    };

    // 生成随机 key
    let key = generate_websocket_key();

    // 额外头。Host/Upgrade/Connection/Sec-WebSocket-* 由我们自己写，
    // 调用方给的同名头忽略掉 —— 让业务能覆盖握手语义只会带来难查的坏连接。
    let mut extra = String::new();
    if !headers_json.is_null() {
        let text = unsafe { CStr::from_ptr(headers_json).to_string_lossy() };
        if let Ok(serde_json::Value::Object(table)) = serde_json::from_str(&text) {
            for (k, v) in table {
                let lower = k.to_lowercase();
                if lower == "host"
                    || lower == "upgrade"
                    || lower == "connection"
                    || lower.starts_with("sec-websocket-")
                {
                    continue;
                }
                // 头值里塞 \r\n 就能注入任意头，必须挡（HTTP 头注入）
                let val = match v {
                    serde_json::Value::String(s) => s,
                    other_item => other_item.to_string(),
                };
                if k.contains(['\r', '\n']) || val.contains(['\r', '\n']) {
                    return -8;
                }
                extra.push_str(&format!("{}: {}\r\n", k, val));
            }
        }
    }

    // 发送升级请求
    let request = format!(
        "GET {} HTTP/1.1\r\n\
         Host: {}:{}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {}\r\n\
         Sec-WebSocket-Version: 13\r\n{}\r\n",
        path, host, port, key, extra
    );

    if transport_val.handshake_write(request.as_bytes()).is_err() {
        return -4;
    }

    // 读取握手响应。
    //
    // 一次 read 未必正好读到响应结尾：服务端常常「101 响应」后紧接着就推第一帧，
    // TCP 会把两者合进同一个报文段。所以要循环读到 \r\n\r\n，并且把响应之后
    // 多读到的字节交给连接对象留着 —— 丢掉的话第一帧就没了，recv 永远在等一个
    // 已经被吃掉的帧（表现为连上却收不到东西，而且时有时无）。
    let mut received: Vec<u8> = Vec::with_capacity(1024);
    let resp_tail;
    loop {
        match transport_val.handshake_read(&mut received) {
            Ok(0) => {
                // TLS 可能只收到协议层记录、还没解出明文，继续泵；
                // 明文那支读到 0 就是对端在握手中途关了
                if matches!(transport_val, Transport::Plain(_)) {
                    return -5;
                }
            }
            Ok(_) => {}
            Err(_) => return -5,
        }
        if let Some(pos) = find_header_end(&received) {
            resp_tail = pos;
            break;
        }
        if received.len() > 64 * 1024 {
            return -5; // 响应头大得离谱，当作坏数据
        }
    }

    let response_str = String::from_utf8_lossy(&received[..resp_tail]);

    // 验证响应
    if !response_str.contains("101") || !response_str.to_lowercase().contains("upgrade") {
        return -6;
    }

    // 响应之后的字节属于 WebSocket 帧流，留给 recv_frame 先消费
    let prefetch = received[resp_tail..].to_vec();

    // 创建 WebSocket 连接
    let ws_conn = WebSocketConnection::from_transport(transport_val, false, prefetch);

    let mut handle_counter = get_ws_handle_counter().lock().unwrap();
    *handle_counter += 1;
    let handle = *handle_counter;

    get_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle, Arc::new(ws_conn));

    handle
}

/// 解析 WebSocket URL
fn parse_websocket_url(url: &str) -> Option<(String, u16, String)> {
    let url = url.trim();
    let (scheme, rest) = if url.starts_with("ws://") {
        ("ws", &url[5..])
    } else if url.starts_with("wss://") {
        ("wss", &url[6..])
    } else {
        return None;
    };

    let default_port = if scheme == "wss" { 443 } else { 80 };

    let (host_port, path) = if let Some(idx) = rest.find('/') {
        (&rest[..idx], &rest[idx..])
    } else {
        (rest, "/")
    };

    let (host, port) = if let Some(idx) = host_port.find(':') {
        let host = &host_port[..idx];
        let port: u16 = host_port[idx + 1..].parse().ok()?;
        (host.to_string(), port)
    } else {
        (host_port.to_string(), default_port)
    };

    Some((host, port, path.to_string()))
}

/// 生成 WebSocket 客户端 key
/// 握手 key 必须是**真随机的 16 字节**（RFC 6455）。
///
/// 原来是从纳秒时间戳移位派生的：同一毫秒内连出去的两条连接 key 会撞，
/// 而且严格的服务端/中间件会因为熵不足拒绝握手。掩码同理 —— 掩码可预测
/// 就削弱了它防代理缓存投毒的本意。
fn generate_websocket_key() -> String {
    use rand::Rng;
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    base64_encode(&bytes)
}

/// 发送文本消息
/// 返回 1 成功, 0 失败
#[no_mangle]
pub extern "C" fn qi_websocket_send_text(handle: i64, message: *const c_char) -> i64 {
    if message.is_null() {
        return 0;
    }

    let text = unsafe { CStr::from_ptr(message).to_string_lossy() };

    // 克隆 Arc 即放池锁，send 在锁外做（send_lock 串行化写，但不挡别的连接、不挡 recv）
    let Some(conn) = get_ws(handle) else {
        return 0;
    };
    match conn.send_text(&text) {
        Ok(_) => 1,
        Err(_) => 0,
    }
}

/// 发送二进制消息
/// 返回 1 成功, 0 失败
#[no_mangle]
pub extern "C" fn qi_websocket_send_binary(handle: i64, data: *const u8, size: i64) -> i64 {
    if data.is_null() || size <= 0 {
        return 0;
    }

    let bytes = unsafe { std::slice::from_raw_parts(data, size as usize) };

    let Some(conn) = get_ws(handle) else {
        return 0;
    };
    match conn.send_binary(bytes) {
        Ok(_) => 1,
        Err(_) => 0,
    }
}

/// 接收消息
/// 返回消息类型: 1=文本, 2=二进制, 8=关闭, 9=ping, 10=pong, 0=错误
/// 消息内容写入 buffer
#[no_mangle]
pub extern "C" fn qi_websocket_recv(handle: i64, buffer: *mut u8, buffer_size: i64) -> i64 {
    if buffer.is_null() || buffer_size <= 0 {
        return 0;
    }

    // 阻塞 recv 在池锁外做（克隆 Arc 即放锁）——不冻结整个 WS 池
    let Some(conn) = get_ws(handle) else {
        return 0;
    };
    match conn.recv_frame() {
        Ok(frame) => {
            let copy_len = std::cmp::min(frame.payload.len(), buffer_size as usize);
            unsafe {
                std::ptr::copy_nonoverlapping(frame.payload.as_ptr(), buffer, copy_len);
            }

            // 自动回复 ping
            if frame.opcode == WebSocketOpcode::Ping {
                let _ = conn.send_pong(&frame.payload);
            }

            frame.opcode as i64
        }
        Err(_) => 0,
    }
}

/// 接收文本消息（简化版本）
/// 返回消息字符串（需释放）
#[no_mangle]
pub extern "C" fn qi_websocket_recv_text(handle: i64) -> *mut c_char {
    // 阻塞 recv 循环在池锁外做：本连接 park 在 read 时，池锁空闲，
    // 别的连接/广播 push 照常进行（send_lock 与本连接的 recv 无关）。
    let Some(conn) = get_ws(handle) else {
        return crate::stdlib::qi_str::rc_cstr_from_str("");
    };
    // 分片累积缓冲：浏览器发大消息时会切成 FIN=0 的首帧 + 若干 Continuation
    let mut assembled: Vec<u8> = Vec::new();
    let mut pending_text = false;
    loop {
        match conn.recv_frame() {
            Ok(frame) => {
                match handle_one_frame(&conn, handle, frame, &mut assembled, &mut pending_text) {
                    FrameResult::Complete(text) => {
                        return crate::stdlib::qi_str::rc_cstr_from_string(text)
                    }
                    FrameResult::Continue => continue,
                    FrameResult::Closed => return crate::stdlib::qi_str::rc_cstr_from_str(""),
                }
            }
            Err(_) => {
                // 读取错误（对端 FIN / 连接重置）：同样要摘掉，否则 fd 泄漏
                conn.disconnect();
                remove_ws(handle);
                break;
            }
        }
    }

    crate::stdlib::qi_str::rc_cstr_from_str("")
}

enum FrameResult {
    Complete(String),
    Continue,
    Closed,
}

/// 一帧的处置，含**分片重组**。
///
/// 这是被上传功能挖出来的真 bug：浏览器发大消息（Chrome 大约 128KB 以上）会切成
/// 「FIN=0 的 Text 首帧 + 若干 Continuation 帧」。以前这里只认 `opcode == Text`
/// 就直接返回 payload，于是大消息只拿到第一片 —— JSON 解析必然失败，而失败是
/// **静默**的（调用方拿到一段残缺文本，解码返回 0，当成坏帧丢掉）。
/// 表现是「小文件传得上去，大文件永远卡在 0%」，服务端日志一个字都没有。
fn handle_one_frame(
    conn: &WebSocketConnection,
    handle: i64,
    frame: WebSocketFrame,
    assembled: &mut Vec<u8>,
    pending_text: &mut bool,
) -> FrameResult {
    // 控制帧可以插在分片中间，不能打断累积
    if frame.opcode == WebSocketOpcode::Ping {
        let _ = conn.send_pong(&frame.payload);
        return FrameResult::Continue;
    }
    if frame.opcode == WebSocketOpcode::Pong {
        return FrameResult::Continue;
    }
    if frame.opcode == WebSocketOpcode::Close {
        // 收到关闭帧：回一个 Close 再切断，并把池条目摘掉。
        // 只标记断开的话条目会一直留在池里攥着 fd（lsof 里就是那些
        // 永远不消失的 CLOSED），连接开够了服务端就再也升级不动。
        let _ = conn.send_close(1000, "");
        conn.disconnect();
        remove_ws(handle);
        return FrameResult::Closed;
    }

    match frame.opcode {
        WebSocketOpcode::Text => {
            if frame.fin {
                // 常态：一帧就是一条完整消息
                return match String::from_utf8(frame.payload) {
                    Ok(text) => FrameResult::Complete(text),
                    Err(_) => FrameResult::Continue,
                };
            }
            // 分片首帧
            assembled.clear();
            assembled.extend_from_slice(&frame.payload);
            *pending_text = true;
            FrameResult::Continue
        }
        WebSocketOpcode::Continuation => {
            if !*pending_text {
                return FrameResult::Continue; // 没有首帧的续帧：协议错，忽略
            }
            assembled.extend_from_slice(&frame.payload);
            if !frame.fin {
                return FrameResult::Continue;
            }
            *pending_text = false;
            let all_items = std::mem::take(assembled);
            match String::from_utf8(all_items) {
                Ok(text) => FrameResult::Complete(text),
                Err(_) => FrameResult::Continue,
            }
        }
        // Binary 走 qi_websocket_recv，这里不管
        _ => FrameResult::Continue,
    }
}

/// 带超时的接收文本：最多等 timeout_ms 毫秒。
///
/// 返回空串有两种含义，调用方用 `qi_websocket_is_connected` 区分：
///   仍连接 → 只是这一轮没消息（超时），可以去干别的（查邮箱、跑定时器）再回来等；
///   已断开 → 对端走了，退出循环。
///
/// 这是「服务端主动推」的地基：连接循环不再死等客户端事件，
/// 而是「等一小会儿客户端 → 处理服务端消息 → 再等一小会儿」，
/// 于是定时器、异步任务结果、后台完成回调都有机会插进来（对标 Phoenix handle_info）。
#[no_mangle]
pub extern "C" fn qi_websocket_recv_text_timeout(handle: i64, timeout_ms: i64) -> *mut c_char {
    let Some(conn) = get_ws(handle) else {
        return crate::stdlib::qi_str::rc_cstr_from_str("");
    };
    let millis = if timeout_ms <= 0 {
        1
    } else {
        timeout_ms as u64
    };
    // 与阻塞版共用同一套分片重组（见 处理一帧）。
    //
    // 超时的语义是「这一轮没等到**完整消息**」：分片收到一半时超时，
    // 已收的片会丢掉 —— 调用方下一轮重新等就是了，不会把半条消息当完整的用。
    let mut assembled: Vec<u8> = Vec::new();
    let mut pending_text = false;
    loop {
        match conn.wait_readable(millis) {
            Ok(true) => {}
            // 超时：连接完好，只是没消息
            Ok(false) => return crate::stdlib::qi_str::rc_cstr_from_str(""),
            Err(_) => {
                conn.disconnect();
                remove_ws(handle);
                return crate::stdlib::qi_str::rc_cstr_from_str("");
            }
        }
        match conn.recv_frame() {
            Ok(frame) => {
                match handle_one_frame(&conn, handle, frame, &mut assembled, &mut pending_text) {
                    FrameResult::Complete(text) => {
                        return crate::stdlib::qi_str::rc_cstr_from_string(text)
                    }
                    FrameResult::Continue => continue,
                    FrameResult::Closed => return crate::stdlib::qi_str::rc_cstr_from_str(""),
                }
            }
            Err(_) => {
                conn.disconnect();
                remove_ws(handle);
                return crate::stdlib::qi_str::rc_cstr_from_str("");
            }
        }
    }
}

/// 发送 ping
/// 返回 1 成功, 0 失败
#[no_mangle]
pub extern "C" fn qi_websocket_ping(handle: i64) -> i64 {
    let Some(conn) = get_ws(handle) else {
        return 0;
    };
    match conn.send_ping(b"ping") {
        Ok(_) => 1,
        Err(_) => 0,
    }
}

/// 关闭 WebSocket 连接
/// 返回 1 成功, 0 失败
#[no_mangle]
pub extern "C" fn qi_websocket_close(handle: i64, code: u16, reason: *const c_char) -> i64 {
    let reason_str = if reason.is_null() {
        "".to_string()
    } else {
        unsafe { CStr::from_ptr(reason).to_string_lossy().to_string() }
    };

    // 先从池里摘掉（短暂持锁），拿到 Arc 后在锁外发关闭帧。
    // 若别的线程正阻塞在 recv（持有 Arc 克隆），流随其调用返回后自然释放。
    let conn = get_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&handle);
    if let Some(conn) = conn {
        let _ = conn.send_close(code, &reason_str);
        // 发完 Close 帧立刻 shutdown：对端阻塞在 read 上，等它自己发现要很久
        // （或者永远发现不了）。RFC 允许主动方在发出 Close 后直接关闭。
        conn.disconnect();
        1
    } else {
        0
    }
}

/// 释放字符串内存（委托 rc_cstr_release：非 RC 指针一次性警告后静默泄漏，不崩溃）
#[no_mangle]
pub extern "C" fn qi_websocket_free_string(s: *mut c_char) {
    crate::stdlib::qi_str::rc_cstr_release(s);
}

/// 检查连接是否仍然有效
/// 返回 1 有效, 0 无效
#[no_mangle]
pub extern "C" fn qi_websocket_is_connected(handle: i64) -> i64 {
    let Some(conn) = get_ws(handle) else {
        return 0;
    };
    if conn.is_connected() {
        1
    } else {
        0
    }
}

/// 将已有的 TCP 连接句柄注册为 WebSocket 连接
/// 用于服务器端：在完成 HTTP 握手后，将 TCP 连接升级为 WebSocket
/// tcp_handle: TCP 连接池中的句柄（不是原始文件描述符）
/// is_server: 1 = 服务器端, 0 = 客户端
/// 返回 WebSocket 句柄 (>0 成功, <0 失败)
#[no_mangle]
pub extern "C" fn qi_websocket_register_tcp(tcp_handle: i64, is_server: i64) -> i64 {
    if tcp_handle < 0 {
        return -1;
    }

    // 从TCP连接池中克隆TcpStream
    // 使用克隆而不是取出，这样原TCP句柄仍然可用于关闭等操作
    let stream = match super::network_ffi::clone_tcp_stream(tcp_handle) {
        Some(s) => s,
        None => {
            eprintln!("[WebSocket] 无法从TCP句柄 {} 获取流", tcp_handle);
            return -1;
        }
    };

    // 设置为阻塞模式
    if let Err(_) = stream.set_nonblocking(false) {
        // 忽略错误，继续使用默认模式
    }

    // 创建 WebSocket 连接
    let ws_conn = WebSocketConnection::from_upgraded_stream(stream, is_server == 1);

    let mut handle_counter = get_ws_handle_counter().lock().unwrap();
    *handle_counter += 1;
    let handle = *handle_counter;

    get_ws_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle, Arc::new(ws_conn));

    handle
}

/// 从 WebSocket 连接池中移除连接但不关闭底层 TCP
/// 用于需要单独管理 TCP 生命周期的场景
/// 返回 1 成功, 0 失败
#[no_mangle]
pub extern "C" fn qi_websocket_unregister(handle: i64) -> i64 {
    let mut ws_pool = get_ws_pool().lock().unwrap();
    if ws_pool.remove(&handle).is_some() {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真跑一遍握手后的连接：用一对 TcpStream 当两端，服务端侧发帧，
    /// 看 处理一帧 的重组逻辑对不对。
    fn make_pair() -> (WebSocketConnection, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let peer = std::net::TcpStream::connect(addr).expect("connect");
        let (service, _) = listener.accept().expect("accept");
        (
            WebSocketConnection::from_upgraded_stream(service, true),
            peer,
        )
    }

    /// 客户端方向的帧（带 mask，和浏览器一样）
    fn client_frame(opcode: u8, fin: bool, payload: &[u8]) -> Vec<u8> {
        let mut f = Vec::new();
        f.push(if fin { 0x80 | opcode } else { opcode });
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        if payload.len() < 126 {
            f.push(0x80 | payload.len() as u8);
        } else if payload.len() < 65536 {
            f.push(0x80 | 126);
            f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            f.push(0x80 | 127);
            f.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        f.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            f.push(b ^ mask[i % 4]);
        }
        f
    }

    /// 分片重组 —— 上传功能挖出来的真 bug 的回归。
    ///
    /// 浏览器发大消息（Chrome 约 128KB 以上）会切成「FIN=0 的 Text 首帧 +
    /// 若干 Continuation」。以前只认 opcode==Text 就直接返回 payload，
    /// 于是大消息只拿到第一片 —— JSON 解析必然失败，而且是**静默**的：
    /// 表现是「小文件传得上去，大文件永远卡在 0%」，日志一个字都没有。
    #[test]
    fn test_fragmented_msg_reassembled() {
        use std::io::Write;
        let (service, mut peer) = make_pair();
        peer.write_all(&client_frame(0x1, false, b"{\"a\":1,"))
            .expect("写首片");
        peer.write_all(&client_frame(0x0, false, b"\"b\":2,"))
            .expect("写中片");
        peer.write_all(&client_frame(0x0, true, b"\"c\":3}"))
            .expect("写尾片");

        let mut assembled = Vec::new();
        let mut pending_text = false;
        let mut out = None;
        for _ in 0..3 {
            let frame = service.recv_frame().expect("收帧");
            if let FrameResult::Complete(text) =
                handle_one_frame(&service, 0, frame, &mut assembled, &mut pending_text)
            {
                out = Some(text);
            }
        }
        assert_eq!(out.as_deref(), Some("{\"a\":1,\"b\":2,\"c\":3}"));
    }

    /// 控制帧可以插在分片中间，不能打断累积（协议允许，浏览器也真会这么干）
    #[test]
    fn test_ping_mid_fragment_preserves_reassembly() {
        use std::io::Write;
        let (service, mut peer) = make_pair();
        peer.write_all(&client_frame(0x1, false, "前".as_bytes()))
            .expect("首片");
        peer.write_all(&client_frame(0x9, true, b"ping"))
            .expect("ping");
        peer.write_all(&client_frame(0x0, true, "后".as_bytes()))
            .expect("尾片");

        let mut assembled = Vec::new();
        let mut pending_text = false;
        let mut out = None;
        for _ in 0..3 {
            let frame = service.recv_frame().expect("收帧");
            if let FrameResult::Complete(text) =
                handle_one_frame(&service, 0, frame, &mut assembled, &mut pending_text)
            {
                out = Some(text);
            }
        }
        assert_eq!(out.as_deref(), Some("前后"));
    }

    /// 不分片的常态一帧照旧
    #[test]
    fn test_single_frame_msg() {
        use std::io::Write;
        let (service, mut peer) = make_pair();
        peer.write_all(&client_frame(0x1, true, b"hello"))
            .expect("写");
        let frame = service.recv_frame().expect("收帧");
        let mut assembled = Vec::new();
        let mut pending_text = false;
        match handle_one_frame(&service, 0, frame, &mut assembled, &mut pending_text) {
            FrameResult::Complete(t) => assert_eq!(t, "hello"),
            _ => panic!("单帧就该直接给出完整消息"),
        }
    }

    /// 超过 64KB 的一帧（走 64 位长度字段）也要收全
    #[test]
    fn test_large_single_frame_64bit_len() {
        use std::io::Write;
        let large_buf = "x".repeat(200_000);
        let (service, mut peer) = make_pair();
        std::thread::spawn(move || {
            let _ = peer.write_all(&client_frame(0x1, true, large_buf.as_bytes()));
        });
        let frame = service.recv_frame().expect("收帧");
        let mut assembled = Vec::new();
        let mut pending_text = false;
        match handle_one_frame(&service, 0, frame, &mut assembled, &mut pending_text) {
            FrameResult::Complete(t) => assert_eq!(t.len(), 200_000),
            _ => panic!("大单帧要一次给全"),
        }
    }

    #[test]
    fn test_base64_encode() {
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_encode(b"world"), "d29ybGQ=");
    }

    #[test]
    fn test_compute_accept_key() {
        // 标准测试向量
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let expected = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";
        assert_eq!(compute_accept_key(key), expected);
    }

    #[test]
    fn test_parse_url() {
        let (host, port, path) = parse_websocket_url("ws://localhost:8080/chat").unwrap();
        assert_eq!(host, "localhost");
        assert_eq!(port, 8080);
        assert_eq!(path, "/chat");

        let (host, port, path) = parse_websocket_url("ws://example.com").unwrap();
        assert_eq!(host, "example.com");
        assert_eq!(port, 80);
        assert_eq!(path, "/");
    }
}
