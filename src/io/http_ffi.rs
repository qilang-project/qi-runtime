//! HTTP 模块 FFI 接口
//!
//! 为 Qi 语言提供 C 接口的 HTTP 客户端操作

use super::http::{HttpClient, HttpMethod, HttpRequest};
use std::collections::HashMap;
use std::ffi::CStr;
use std::io::{Read, Write};
use std::os::raw::c_char;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;

// 全局 HTTP 客户端
static HTTP_CLIENT: OnceLock<Mutex<HttpClient>> = OnceLock::new();

// HTTP 请求池（用于异步请求管理）
static HTTP_REQ_POOL: OnceLock<Mutex<HashMap<i64, HttpRequest>>> = OnceLock::new();
static REQ_HANDLE_COUNTER: OnceLock<Mutex<i64>> = OnceLock::new();

#[allow(non_snake_case)]
fn get_http_client() -> &'static Mutex<HttpClient> {
    HTTP_CLIENT.get_or_init(|| Mutex::new(HttpClient::new()))
}

fn get_req_pool() -> &'static Mutex<HashMap<i64, HttpRequest>> {
    HTTP_REQ_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_req_handle_counter() -> &'static Mutex<i64> {
    REQ_HANDLE_COUNTER.get_or_init(|| Mutex::new(0))
}

/// 初始化 HTTP 模块
#[no_mangle]
pub extern "C" fn qi_http_init() -> i64 {
    let _client = get_http_client();
    1 // 成功
}

/// 真实的阻塞 HTTP 请求（基于 reqwest，编译器已依赖）。
/// 失败时返回 Err(错误信息)，调用方转成字符串返回给 Qi。
#[allow(non_snake_case)]
fn exec_http_request(
    method: reqwest::Method,
    addr: &str,
    json_body: Option<String>,
) -> Result<String, String> {
    let client = crate::io::tls_client::build_http_client()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("构建客户端失败: {}", e))?;
    let mut builder = client.request(method, addr);
    if let Some(body) = json_body {
        builder = builder
            .header("Content-Type", "application/json")
            .body(body);
    }
    let response = builder.send().map_err(|e| format!("请求失败: {}", e))?;
    response.text().map_err(|e| format!("读取响应失败: {}", e))
}

#[allow(non_snake_case)]
fn to_c_string(text: String) -> *mut c_char {
    crate::stdlib::qi_str::rc_cstr_from_string(text)
}

/// HTTP GET 请求
/// 返回响应体字符串（需要调用 qi_http_free_string 释放）
#[no_mangle]
pub extern "C" fn qi_http_get(url: *const c_char) -> *mut c_char {
    if url.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();
        match exec_http_request(reqwest::Method::GET, &addr, None) {
            Ok(resp_body) => to_c_string(resp_body),
            Err(err) => to_c_string(format!("HTTP错误: {}", err)),
        }
    }
}

/// HTTP POST 请求
/// 返回响应体字符串（需要调用 qi_http_free_string 释放）
#[no_mangle]
pub extern "C" fn qi_http_post(url: *const c_char, body: *const c_char) -> *mut c_char {
    if url.is_null() || body.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();
        let req_body = CStr::from_ptr(body).to_string_lossy().to_string();
        match exec_http_request(reqwest::Method::POST, &addr, Some(req_body)) {
            Ok(resp_body) => to_c_string(resp_body),
            Err(err) => to_c_string(format!("HTTP错误: {}", err)),
        }
    }
}

/// 下载二进制到文件（HTTP GET → 直接落盘）
///
/// 上面那些请求函数返回的都是 `*mut c_char`，也就是 qi 的 `字符串`；
/// 二进制过一遍 UTF-8 必坏（`to_string_lossy` 会把非法字节换成 U+FFFD），
/// 所以 wav/mp3/图片/模型权重一个都下不了。这里按**字节**写文件，
/// 中间不做任何编码转换。
///
/// 返回写入的字节数；失败返回负数：
///   -1 参数为空　-2 请求失败　-3 HTTP 状态非 2xx　-4 写文件失败
///
/// **状态码单独判掉是要紧的**：404 之类返回的是一个 HTML 错误页，
/// 不看状态就会把那页 HTML 存成 .wav，等到播放才发现，排查起来很绕。
#[no_mangle]
pub extern "C" fn qi_http_download_file(url: *const c_char, path: *const c_char) -> i64 {
    if url.is_null() || path.is_null() {
        return -1;
    }

    let (addr, target) = unsafe {
        (
            CStr::from_ptr(url).to_string_lossy().to_string(),
            CStr::from_ptr(path).to_string_lossy().to_string(),
        )
    };

    let client = match crate::io::tls_client::build_http_client()
        .timeout(Duration::from_secs(300))
        .build()
    {
        Ok(c) => c,
        Err(_) => return -2,
    };

    let response = match client.get(&addr).send() {
        Ok(r) => r,
        Err(_) => return -2,
    };
    if !response.status().is_success() {
        return -3;
    }
    let bytes = match response.bytes() {
        Ok(b) => b,
        Err(_) => return -2,
    };

    match std::fs::write(&target, &bytes) {
        Ok(()) => bytes.len() as i64,
        Err(_) => -4,
    }
}

/// HTTP PUT 请求
#[no_mangle]
pub extern "C" fn qi_http_put(url: *const c_char, body: *const c_char) -> *mut c_char {
    if url.is_null() || body.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();
        let req_body = CStr::from_ptr(body).to_string_lossy().to_string();
        match exec_http_request(reqwest::Method::PUT, &addr, Some(req_body)) {
            Ok(resp_body) => to_c_string(resp_body),
            Err(err) => to_c_string(format!("HTTP错误: {}", err)),
        }
    }
}

/// HTTP DELETE 请求
#[no_mangle]
pub extern "C" fn qi_http_delete(url: *const c_char) -> *mut c_char {
    if url.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();
        match exec_http_request(reqwest::Method::DELETE, &addr, None) {
            Ok(resp_body) => to_c_string(resp_body),
            Err(err) => to_c_string(format!("HTTP错误: {}", err)),
        }
    }
}

/// HTTP HEAD 请求
/// 返回响应头信息（需要调用 qi_http_free_string 释放）
#[no_mangle]
pub extern "C" fn qi_http_head(url: *const c_char) -> *mut c_char {
    if url.is_null() {
        return std::ptr::null_mut();
    }

    // 真发 HEAD。原来走 HttpClient::execute —— 那是 simulate_http_request，
    // 永远 200，跟 获取状态码 同一个坑（见下）。
    unsafe {
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();
        match real_status_code(reqwest::Method::HEAD, &addr) {
            Ok(code) => crate::stdlib::qi_str::rc_cstr_from_string(format!("Status: {}", code)),
            Err(err) => crate::stdlib::qi_str::rc_cstr_from_string(format!("HTTP错误: {}", err)),
        }
    }
}

/// 真发一次请求，只要状态码。GET/POST 那几条 2026-05 就换成 reqwest 了，
/// 获取状态码 / 请求头 两条一直留在旧的模拟客户端上没人发现 —— 直到
/// tests/wasm/http断言.sh 拿原生和 wasm 对拍：服务器回 201，原生打出 200。
fn real_status_code(method: reqwest::Method, addr: &str) -> Result<u16, String> {
    let client = crate::io::tls_client::build_http_client()
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .request(method, addr)
        .send()
        .map_err(|e| e.to_string())?;
    Ok(response.status().as_u16())
}

/// HTTP PATCH 请求
/// 返回响应体字符串（需要调用 qi_http_free_string 释放）
#[no_mangle]
pub extern "C" fn qi_http_patch(url: *const c_char, body: *const c_char) -> *mut c_char {
    if url.is_null() || body.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();
        let req_body = CStr::from_ptr(body).to_string_lossy().to_string();
        match exec_http_request(reqwest::Method::PATCH, &addr, Some(req_body)) {
            Ok(resp_body) => to_c_string(resp_body),
            Err(err) => to_c_string(format!("HTTP错误: {}", err)),
        }
    }
}

/// HTTP OPTIONS 请求
/// 返回响应体字符串（需要调用 qi_http_free_string 释放）
#[no_mangle]
pub extern "C" fn qi_http_options(url: *const c_char) -> *mut c_char {
    if url.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();
        match exec_http_request(reqwest::Method::OPTIONS, &addr, None) {
            Ok(resp_body) => to_c_string(resp_body),
            Err(err) => to_c_string(format!("HTTP错误: {}", err)),
        }
    }
}

/// 通用 HTTP 请求：method, url, 头(JSON对象字符串 {"K":"V"}), body。
/// 返回 JSON 字符串：{"status":200,"headers":{...小写键...},"body":"..."}。
/// SSE/text 体原样放进 body，由调用方（Qi）自行解析 data: 行。
#[no_mangle]
pub extern "C" fn qi_http_request(
    method: *const c_char,
    url: *const c_char,
    headers_json: *const c_char,
    body: *const c_char,
) -> *mut c_char {
    if method.is_null() || url.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        let method_str = CStr::from_ptr(method).to_string_lossy().to_uppercase();
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();
        let header_text = if headers_json.is_null() {
            String::new()
        } else {
            CStr::from_ptr(headers_json).to_string_lossy().to_string()
        };
        let body_text = if body.is_null() {
            String::new()
        } else {
            CStr::from_ptr(body).to_string_lossy().to_string()
        };

        let method = match reqwest::Method::from_bytes(method_str.as_bytes()) {
            Ok(m) => m,
            Err(_) => reqwest::Method::GET,
        };
        let result = (|| -> Result<serde_json::Value, String> {
            let client = crate::io::tls_client::build_http_client()
                .timeout(std::time::Duration::from_secs(300))
                .build()
                .map_err(|e| e.to_string())?;
            let mut builder = client.request(method, &addr);
            // 自定义头
            if !header_text.is_empty() {
                if let Ok(serde_json::Value::Object(m)) =
                    serde_json::from_str::<serde_json::Value>(&header_text)
                {
                    for (k, v) in m {
                        if let Some(vs) = v.as_str() {
                            builder = builder.header(k, vs);
                        }
                    }
                }
            }
            if !body_text.is_empty() {
                builder = builder.body(body_text);
            }
            let response = builder.send().map_err(|e| e.to_string())?;
            let state = response.status().as_u16();
            let mut header_obj = serde_json::Map::new();
            for (k, v) in response.headers().iter() {
                header_obj.insert(
                    k.as_str().to_lowercase(),
                    serde_json::Value::String(v.to_str().unwrap_or("").to_string()),
                );
            }
            let body = response.text().map_err(|e| e.to_string())?;
            Ok(serde_json::json!({"status": state, "headers": header_obj, "body": body}))
        })();
        let output = match result {
            Ok(v) => v.to_string(),
            Err(e) => {
                serde_json::json!({"status":0,"headers":{},"body":format!("HTTP错误: {}", e)})
                    .to_string()
            }
        };
        to_c_string(output)
    }
}

/// 创建 HTTP 请求（返回请求句柄）
#[no_mangle]
pub extern "C" fn qi_http_request_create(method: *const c_char, url: *const c_char) -> i64 {
    if method.is_null() || url.is_null() {
        return -1;
    }

    unsafe {
        let method_name = CStr::from_ptr(method).to_string_lossy().to_string();
        let addr = CStr::from_ptr(url).to_string_lossy().to_string();

        let method = match method_name.to_uppercase().as_str() {
            "GET" => HttpMethod::Get,
            "POST" => HttpMethod::Post,
            "PUT" => HttpMethod::Put,
            "DELETE" => HttpMethod::Delete,
            "HEAD" => HttpMethod::Head,
            "PATCH" => HttpMethod::Patch,
            "OPTIONS" => HttpMethod::Options,
            _ => HttpMethod::Get,
        };

        let mut req = HttpRequest::get(addr);
        req.method = method;

        let mut handle_counter = get_req_handle_counter().lock().unwrap();
        *handle_counter += 1;
        let handle = *handle_counter;

        let mut req_pool = get_req_pool().lock().unwrap();
        req_pool.insert(handle, req);

        handle
    }
}

/// 设置请求头
#[no_mangle]
pub extern "C" fn qi_http_request_set_header(
    handle: i64,
    name: *const c_char,
    value: *const c_char,
) -> i64 {
    if name.is_null() || value.is_null() {
        return 0;
    }

    unsafe {
        let header_name = CStr::from_ptr(name).to_string_lossy().to_string();
        let header_val = CStr::from_ptr(value).to_string_lossy().to_string();

        let mut req_pool = get_req_pool().lock().unwrap();
        if let Some(req) = req_pool.get_mut(&handle) {
            req.headers.insert(header_name, header_val);
            1
        } else {
            0
        }
    }
}

/// 设置请求体
#[no_mangle]
pub extern "C" fn qi_http_request_set_body(handle: i64, body: *const c_char) -> i64 {
    if body.is_null() {
        return 0;
    }

    unsafe {
        let req_body = CStr::from_ptr(body).to_string_lossy().to_string();

        let mut req_pool = get_req_pool().lock().unwrap();
        if let Some(req) = req_pool.get_mut(&handle) {
            req.body = Some(req_body.into_bytes());
            1
        } else {
            0
        }
    }
}

/// 设置请求超时（毫秒）
#[no_mangle]
pub extern "C" fn qi_http_request_set_timeout(handle: i64, timeout_ms: i64) -> i64 {
    if timeout_ms <= 0 {
        return 0;
    }

    let mut req_pool = get_req_pool().lock().unwrap();
    if let Some(req) = req_pool.get_mut(&handle) {
        req.timeout = Duration::from_millis(timeout_ms as u64);
        1
    } else {
        0
    }
}

/// 设置超时，单位**秒**。
///
/// `qi_http_request_set_timeout` 收的是毫秒，而它的名字里没有单位 ——
/// `设置超时(请求, 180)` 看着像三分钟，实际是 0.18 秒，请求当场挂掉，
/// 报出来的还是笼统的 "error sending request"，完全看不出是超时。
/// 调 LLM 出图这种动辄几十秒的接口最容易踩。
#[no_mangle]
pub extern "C" fn qi_http_request_set_timeout_secs(handle: i64, timeout_s: i64) -> i64 {
    if timeout_s <= 0 {
        return 0;
    }
    qi_http_request_set_timeout(handle, timeout_s.saturating_mul(1000))
}

/// 执行 HTTP 请求（真 reqwest —— 带上 set_header 设的自定义头 + body + timeout）。
/// 返回响应**体**字符串（需要调用 qi_http_free_string 释放）。
///
/// 之前这里走的是 http.rs 的桩 `HttpClient::execute`，恒返回 "Hello, World!"，
/// 于是 创建请求/设置请求头/执行请求 这条 builder 路径根本发不出真请求
/// （Authorization 之类的自定义头也就无从谈起）。改为直接用 reqwest 阻塞客户端，
/// 与 qi_http_request 同一实现，把请求池里的 method/url/headers/body/timeout 全部带上。
#[no_mangle]
pub extern "C" fn qi_http_request_execute(handle: i64) -> *mut c_char {
    let req = {
        let mut req_pool = get_req_pool().lock().unwrap();
        req_pool.remove(&handle)
    };
    let req = match req {
        Some(r) => r,
        None => return std::ptr::null_mut(),
    };

    let result = (|| -> Result<String, String> {
        let client = crate::io::tls_client::build_http_client()
            .timeout(req.timeout)
            .build()
            .map_err(|e| format!("构建客户端失败: {}", e))?;
        let method = reqwest::Method::from_bytes(req.method.as_str().as_bytes())
            .unwrap_or(reqwest::Method::GET);
        let mut builder = client.request(method, &req.url);
        for (k, v) in req.headers.iter() {
            builder = builder.header(k, v);
        }
        if let Some(body) = req.body {
            builder = builder.body(body);
        }
        let response = builder.send().map_err(|e| format!("请求失败: {}", e))?;
        response.text().map_err(|e| format!("读取响应失败: {}", e))
    })();

    match result {
        Ok(resp_body) => crate::stdlib::qi_str::rc_cstr_from_string(resp_body),
        Err(err) => crate::stdlib::qi_str::rc_cstr_from_string(format!("HTTP错误: {}", err)),
    }
}

/// 获取 HTTP 状态码：真发一次 GET，返回状态码；发不出去返回 -1。
/// （曾经是「简化版，返回 200 表示成功」—— 也就是不管服务器回什么都 200。）
#[no_mangle]
pub extern "C" fn qi_http_get_status(url: *const c_char) -> i64 {
    if url.is_null() {
        return -1;
    }
    let addr = unsafe { CStr::from_ptr(url).to_string_lossy().to_string() };
    match real_status_code(reqwest::Method::GET, &addr) {
        Ok(code) => code as i64,
        Err(_) => -1,
    }
}

/// 执行请求，把响应体**按字节**写进文件。
///
/// 上面的 `qi_http_request_execute` 返回 `*mut c_char`（qi 的 `字符串`），二进制
/// 过一遍 UTF-8 必坏 —— wav / mp3 / 图片一个都下不了。`qi_http_download_file`
/// 能按字节落盘，但它只做 GET，而本地 TTS 那类接口是 **POST + JSON 请求体**
/// 才换得回音频。这个函数补上中间那一格：请求照旧用 创建请求/设置请求头/
/// 设置请求体 构建，只是取回来的东西直接进磁盘，不经过字符串。
///
/// 返回写入的字节数；失败返回负数：
///   -1 句柄不存在或路径为空　-2 请求失败　-3 HTTP 状态非 2xx　-4 写文件失败
///
/// 状态码单独判掉是要紧的：出错时服务端返回的是一段 JSON 错误说明，
/// 不看状态就会把那段 JSON 存成 .wav，一直到播放才发现。
#[no_mangle]
pub extern "C" fn qi_http_request_execute_to_file(handle: i64, path: *const c_char) -> i64 {
    if path.is_null() {
        return -1;
    }
    let target = unsafe { CStr::from_ptr(path).to_string_lossy().to_string() };

    let req = {
        let mut req_pool = get_req_pool().lock().unwrap();
        req_pool.remove(&handle)
    };
    let req = match req {
        Some(r) => r,
        None => return -1,
    };

    let client = match crate::io::tls_client::build_http_client()
        .timeout(req.timeout)
        .build()
    {
        Ok(c) => c,
        Err(_) => return -2,
    };
    let method =
        reqwest::Method::from_bytes(req.method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut builder = client.request(method, &req.url);
    for (k, v) in req.headers.iter() {
        builder = builder.header(k, v);
    }
    if let Some(body) = req.body {
        builder = builder.body(body);
    }

    let response = match builder.send() {
        Ok(r) => r,
        Err(_) => return -2,
    };
    if !response.status().is_success() {
        return -3;
    }
    let bytes = match response.bytes() {
        Ok(b) => b,
        Err(_) => return -2,
    };
    match std::fs::write(&target, &bytes) {
        Ok(()) => bytes.len() as i64,
        Err(_) => -4,
    }
}

/// 释放 HTTP 响应字符串（委托 rc_cstr_release：非 RC 指针一次性警告后静默泄漏，不崩溃）
#[no_mangle]
pub extern "C" fn qi_http_free_string(s: *mut c_char) {
    crate::stdlib::qi_str::rc_cstr_release(s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn test_http_init() {
        let result = qi_http_init();
        assert_eq!(result, 1);
    }

    // 下载的**成功**路径要联网，所以这里只测错误路径 —— 但错误路径恰恰是
    // 最容易写错、后果最难查的那一半：把 404 的 HTML 错误页存成 .wav，
    // 要等到播放才发现。
    //
    // 用 127.0.0.1:1 而不是某个不存在的域名：连接立刻被拒，不走 DNS，
    // 在没有外网的 CI 上也是稳定的几毫秒。
    #[test]
    fn test_download_fail_leaves_no_partial_file() {
        let target = std::env::temp_dir().join("qi下载失败测试.bin");
        let _ = std::fs::remove_file(&target);

        let url = CString::new("http://127.0.0.1:1/不存在").unwrap();
        let path = CString::new(target.to_string_lossy().as_ref()).unwrap();
        let result = qi_http_download_file(url.as_ptr(), path.as_ptr());

        assert_eq!(result, -2, "连不上应当返回 -2");
        assert!(!target.exists(), "请求失败时不该创建文件");
    }

    #[test]
    fn test_download_null_arg_returns_neg1() {
        let path = CString::new("/tmp/qi下载空参测试.bin").unwrap();
        assert_eq!(
            qi_http_download_file(std::ptr::null(), path.as_ptr()),
            -1,
            "网址为空"
        );
        let url = CString::new("http://127.0.0.1:1/x").unwrap();
        assert_eq!(
            qi_http_download_file(url.as_ptr(), std::ptr::null()),
            -1,
            "路径为空"
        );
    }

    #[test]
    #[ignore] // 需要联网：qi_http_get 现已是真实 HTTP 请求（不再是 Hello,World 模拟）
    fn test_http_get() {
        qi_http_init();

        let url = CString::new("https://example.com").unwrap();
        let response = qi_http_get(url.as_ptr());

        assert!(!response.is_null());
        let response_str = unsafe { CStr::from_ptr(response).to_string_lossy().into_owned() };
        qi_http_free_string(response);
        // 真实响应应是 example.com 的页面内容
        assert!(
            response_str.contains("Example Domain"),
            "got: {}",
            &response_str[..response_str.len().min(120)]
        );
    }

    #[test]
    fn test_http_request_builder() {
        qi_http_init();

        let method = CString::new("POST").unwrap();
        let url = CString::new("https://api.example.com").unwrap();
        let handle = qi_http_request_create(method.as_ptr(), url.as_ptr());
        assert!(handle > 0);

        let header_name = CString::new("Content-Type").unwrap();
        let header_value = CString::new("application/json").unwrap();
        let result =
            qi_http_request_set_header(handle, header_name.as_ptr(), header_value.as_ptr());
        assert_eq!(result, 1);

        let body = CString::new("{\"test\":\"data\"}").unwrap();
        let result = qi_http_request_set_body(handle, body.as_ptr());
        assert_eq!(result, 1);

        let result = qi_http_request_set_timeout(handle, 5000);
        assert_eq!(result, 1);
    }
}

// ==================== HTTP 服务器功能 ====================

use std::net::TcpListener;

// HTTP 服务器池
static HTTP_SERVER_POOL: OnceLock<Mutex<HashMap<i64, TcpListener>>> = OnceLock::new();
static SERVER_HANDLE_COUNTER: OnceLock<Mutex<i64>> = OnceLock::new();

fn get_server_pool() -> &'static Mutex<HashMap<i64, TcpListener>> {
    HTTP_SERVER_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_server_handle_counter() -> &'static Mutex<i64> {
    SERVER_HANDLE_COUNTER.get_or_init(|| Mutex::new(0))
}

/// 创建 HTTP 服务器并开始监听
/// 返回服务器句柄（<0 表示错误）
#[no_mangle]
pub extern "C" fn qi_http_server_create(host: *const c_char, port: i64) -> i64 {
    if host.is_null() {
        return -1;
    }

    unsafe {
        let host = CStr::from_ptr(host).to_string_lossy().to_string();
        let port = port as u16; // Convert i64 to u16 for TCP port
        let addr = format!("{}:{}", host, port);

        match TcpListener::bind(&addr) {
            Ok(tcp_listener) => {
                let mut counter = get_server_handle_counter().lock().unwrap();
                *counter += 1;
                let handle = *counter;

                let mut server_pool = get_server_pool().lock().unwrap();
                server_pool.insert(handle, tcp_listener);

                handle
            }
            Err(_) => -1,
        }
    }
}

/// 接受客户端连接并返回请求信息（阻塞）
/// 返回格式："METHOD /path HTTP/1.1\nHeader: value\n\nbody"
/// 返回字符串需要调用 qi_http_free_string 释放
#[no_mangle]
pub extern "C" fn qi_http_server_accept(server_handle: i64) -> *mut c_char {
    let mut server_pool = get_server_pool().lock().unwrap();

    if let Some(tcp_listener) = server_pool.get_mut(&server_handle) {
        match tcp_listener.accept() {
            Ok((mut stream, _addr)) => {
                // 读取HTTP请求
                let mut buf = vec![0u8; 8192];
                match stream.read(&mut buf) {
                    Ok(size) => {
                        if size > 0 {
                            if let Ok(req_text) = String::from_utf8(buf[..size].to_vec()) {
                                // 返回完整的HTTP请求文本
                                return crate::stdlib::qi_str::rc_cstr_from_string(req_text);
                            }
                        }
                    }
                    Err(_) => {}
                }
            }
            Err(_) => {}
        }
    }

    std::ptr::null_mut()
}

/// 接受客户端连接并处理（带响应）
/// 返回格式："METHOD|/path|body" （使用|分隔）
/// 响应会自动发送
#[no_mangle]
pub extern "C" fn qi_http_server_handle_request(
    server_handle: i64,
    response_body: *const c_char,
    status_code: i64,
) -> *mut c_char {
    if response_body.is_null() {
        return std::ptr::null_mut();
    }

    let mut server_pool = get_server_pool().lock().unwrap();

    if let Some(tcp_listener) = server_pool.get_mut(&server_handle) {
        match tcp_listener.accept() {
            Ok((mut stream, _addr)) => {
                // 读取HTTP请求
                let mut buf = vec![0u8; 8192];
                let req_info = match stream.read(&mut buf) {
                    Ok(size) if size > 0 => {
                        if let Ok(req_text) = String::from_utf8(buf[..size].to_vec()) {
                            // 解析请求行
                            if let Some(first_line) = req_text.lines().next() {
                                let part_item: Vec<&str> = first_line.split_whitespace().collect();
                                if part_item.len() >= 2 {
                                    let method = part_item[0];
                                    let path = part_item[1];

                                    // 查找请求体（在空行之后）
                                    let req_body = if let Some(pos) = req_text.find("\r\n\r\n") {
                                        req_text[pos + 4..].to_string()
                                    } else if let Some(pos) = req_text.find("\n\n") {
                                        req_text[pos + 2..].to_string()
                                    } else {
                                        String::new()
                                    };

                                    Some(format!("{}|{}|{}", method, path, req_body))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                // 发送响应
                unsafe {
                    let resp_body = CStr::from_ptr(response_body).to_string_lossy();
                    let status_text = match status_code {
                        200 => "OK",
                        201 => "Created",
                        400 => "Bad Request",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        _ => "Unknown",
                    };

                    let response = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
                        status_code,
                        status_text,
                        resp_body.len(),
                        resp_body
                    );

                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }

                // 返回请求信息
                if let Some(info) = req_info {
                    return crate::stdlib::qi_str::rc_cstr_from_string(info);
                }
            }
            Err(_) => {}
        }
    }

    std::ptr::null_mut()
}

/// 发送HTTP响应到客户端
/// 简化版本：只需要服务器句柄和响应内容
#[no_mangle]
pub extern "C" fn qi_http_server_send_response(
    // 简化版直接写当前连接，不按句柄分发；留在签名里是为了 ABI 稳定
    _server_handle: i64,
    response_body: *const c_char,
) -> i64 {
    if response_body.is_null() {
        return -1;
    }

    // 这个函数需要与 accept 配合使用
    // 实际场景中，我们需要保存每个连接的流
    // 这里返回成功，实际发送在 handle_request 中完成
    1
}

/// 关闭 HTTP 服务器
/// 返回 1 成功，0 失败
#[no_mangle]
pub extern "C" fn qi_http_server_close(server_handle: i64) -> i64 {
    let mut server_pool = get_server_pool().lock().unwrap();
    if server_pool.remove(&server_handle).is_some() {
        1
    } else {
        0
    }
}
