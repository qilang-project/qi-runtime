//! LLM 模块 FFI 接口
//!
//! 为 Qi 语言提供 C 接口的 LLM 调用函数

#![allow(non_snake_case)]

use rand::TryRng;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error as _;
use std::ffi::CStr;
use std::io::Read;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

// LLM 会话池
static LLM_SESSION_POOL: OnceLock<Mutex<HashMap<i64, LlmSession>>> = OnceLock::new();
static SESSION_COUNTER: OnceLock<Mutex<i64>> = OnceLock::new();
static LLM_STREAM_POOL: OnceLock<Mutex<HashMap<i64, LlmStream>>> = OnceLock::new();
static STREAM_COUNTER: OnceLock<Mutex<i64>> = OnceLock::new();
static RELIABLE_STREAM_POOL: OnceLock<Mutex<HashMap<i64, Arc<ReliableStream>>>> = OnceLock::new();
static ALLOCATED_RELIABLE_HANDLES: OnceLock<Mutex<HashSet<i64>>> = OnceLock::new();

fn get_session_pool() -> &'static Mutex<HashMap<i64, LlmSession>> {
    LLM_SESSION_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_session_counter() -> &'static Mutex<i64> {
    SESSION_COUNTER.get_or_init(|| Mutex::new(0))
}

fn get_stream_pool() -> &'static Mutex<HashMap<i64, LlmStream>> {
    LLM_STREAM_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_stream_counter() -> &'static Mutex<i64> {
    STREAM_COUNTER.get_or_init(|| Mutex::new(0))
}

fn get_reliable_stream_pool() -> &'static Mutex<HashMap<i64, Arc<ReliableStream>>> {
    RELIABLE_STREAM_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn alloc_reliable_stream_handle() -> i64 {
    let mut 已分配 = ALLOCATED_RELIABLE_HANDLES
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap();
    loop {
        let 句柄 =
            (rand::rngs::SysRng.try_next_u64().expect("系统随机源不可用") & i64::MAX as u64) as i64;
        if 句柄 != 0 && 已分配.insert(句柄) {
            return 句柄;
        }
    }
}

/// LLM 会话结构
#[derive(Debug, Clone)]
struct LlmSession {
    /// API 端点
    端点: String,
    /// API 密钥
    密钥: Option<String>,
    /// 模型名称
    模型: String,
    /// 对话历史，使用 OpenAI-compatible message JSON 表示，便于保存 tool_calls/tool 结果
    历史: Vec<Value>,
    /// 每次历史变更递增，供可靠流提交做 compare-and-swap。
    历史版本: i64,
    /// 可用工具定义
    工具列表: Vec<Value>,
    /// provider-safe 工具名 -> Qi 原始工具名
    工具名称映射: HashMap<String, String>,
    /// 配置参数
    配置: HashMap<String, String>,
    /// 最近一次**非流式**请求的 token 用量 (prompt, completion, total)；未知/未请求为 0。
    最近用量: (i64, i64, i64),
    /// 会话预算：token 上限（0 = 不限）与累计已用 total。超限后再调用直接拒绝（不打 API）。
    预算上限: i64,
    累计用量: i64,
    /// 最近一次请求的**提示缓存** token：(缓存读, 缓存写)。由 qi 侧从响应体里
    /// 按 provider 提取后经 qi_llm_record_cache 送进来；未知/未请求为 0。
    /// 新字段用英文名（既有中文字段是历史风格，不顺手改）。
    last_cache: (i64, i64),
    /// 会话累计缓存读 / 缓存写 token。**跟 累计用量 分开计**：
    /// 累计用量 的语义（= 各家 usage 的 total 之和）保持原样不动，
    /// 缓存量另立两个计数器，谁要算真实输入量自己加，见 qi_llm_record_cache 的注释。
    cache_read_total: i64,
    cache_write_total: i64,
    /// 提供商："openai"（默认，OpenAI-compatible chat completions）/"anthropic"/"gemini"。
    /// 经 设置配置(会话,"provider",..) 切换。历史始终以 OpenAI 消息格式为内部规范表示，
    /// 请求时按提供商翻译形状，响应再归一化回 OpenAI assistant 消息。
    提供商: String,
}

impl LlmSession {
    fn new(端点: String, 模型: String, 密钥: Option<String>) -> Self {
        Self {
            // 存原始端点（去尾斜杠），实际请求 URL 由 请求端点() 按提供商推导。
            端点: 端点.trim_end_matches('/').to_string(),
            密钥,
            模型,
            历史: Vec::new(),
            历史版本: 0,
            工具列表: Vec::new(),
            工具名称映射: HashMap::new(),
            配置: HashMap::new(),
            最近用量: (0, 0, 0),
            预算上限: 0,
            累计用量: 0,
            last_cache: (0, 0),
            cache_read_total: 0,
            cache_write_total: 0,
            提供商: "openai".to_string(),
        }
    }

    /// 按提供商推导实际请求 URL：
    /// - openai：base + /chat/completions（已带则原样，兼容旧行为）
    /// - anthropic：base + /v1/messages（base 已到 /v1 则补 /messages）
    /// - gemini：base + /models/<model>:generateContent（已含 :generateContent 则原样）
    fn request_endpoint(&self) -> String {
        let 基 = self.端点.trim_end_matches('/');
        match self.提供商.as_str() {
            "anthropic" => {
                if 基.ends_with("/messages") {
                    基.to_string()
                } else if 基.ends_with("/v1") {
                    format!("{}/messages", 基)
                } else {
                    format!("{}/v1/messages", 基)
                }
            }
            "gemini" => {
                if 基.contains(":generateContent") {
                    基.to_string()
                } else if 基.ends_with("/models") {
                    format!("{}/{}:generateContent", 基, self.模型)
                } else {
                    format!("{}/models/{}:generateContent", 基, self.模型)
                }
            }
            _ => {
                if 基.ends_with("/chat/completions") {
                    基.to_string()
                } else {
                    format!("{}/chat/completions", 基)
                }
            }
        }
    }

    /// 预算闸：超限返回 Err（不打 API）。每次非流式调用前查。
    fn check_budget(&self) -> Result<(), String> {
        if self.预算上限 > 0 && self.累计用量 >= self.预算上限 {
            return Err(format!(
                "预算超限: 已用 {} / 上限 {} tokens",
                self.累计用量, self.预算上限
            ));
        }
        Ok(())
    }

    /// 从响应体提取 (cache_read, cache_write) token 数；缺失为 (0, 0)。
    fn extract_cache_usage(&self, 响应体: &Value) -> (i64, i64) {
        match self.提供商.as_str() {
            "anthropic" => {
                let u = 响应体.get("usage");
                let 取 = |k: &str| {
                    u.and_then(|u| u.get(k))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0)
                };
                (
                    取("cache_read_input_tokens"),
                    取("cache_creation_input_tokens"),
                )
            }
            "gemini" => {
                let r = 响应体
                    .get("usageMetadata")
                    .and_then(|u| u.get("cachedContentTokenCount"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                (r, 0)
            }
            _ => {
                let u = 响应体.get("usage");
                let r = u
                    .and_then(|u| u.get("prompt_tokens_details"))
                    .and_then(|d| d.get("cached_tokens"))
                    .and_then(|v| v.as_i64())
                    .or_else(|| {
                        u.and_then(|u| u.get("prompt_cache_hit_tokens"))
                            .and_then(|v| v.as_i64())
                    })
                    .unwrap_or(0);
                let w = u
                    .and_then(|u| u.get("prompt_cache_miss_tokens"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                (r, w)
            }
        }
    }

    fn record_response_usage(&mut self, 响应体: &Value) {
        self.最近用量 = self.extract_usage(响应体);
        self.record_budget_usage();
        let (r, w) = self.extract_cache_usage(响应体);
        if r > 0 || w > 0 {
            self.last_cache = (r, w);
            self.cache_read_total += r;
            self.cache_write_total += w;
        }
    }

    /// 是否开启提示缓存断点（配置键 prompt_cache = "1" / "true" / "ephemeral" / "auto"）。
    fn prompt_cache_enabled(&self) -> bool {
        matches!(
            self.配置
                .get("prompt_cache")
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref(),
            Some("1" | "true" | "ephemeral" | "auto")
        )
    }

    /// 预算记账：最近用量.total 累进 累计用量。
    fn record_budget_usage(&mut self) {
        self.累计用量 += self.最近用量.2;
    }

    /// 从响应体提取 (prompt, completion, total) token 数；缺失为 0。按提供商认字段：
    /// openai: usage.prompt_tokens/completion_tokens/total_tokens
    /// anthropic: usage.input_tokens/output_tokens（total = 两者之和）
    /// gemini: usageMetadata.promptTokenCount/candidatesTokenCount/totalTokenCount
    fn extract_usage(&self, 响应体: &Value) -> (i64, i64, i64) {
        match self.提供商.as_str() {
            "anthropic" => {
                let u = 响应体.get("usage");
                let 取 = |k: &str| {
                    u.and_then(|u| u.get(k))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0)
                };
                let (入, 出) = (取("input_tokens"), 取("output_tokens"));
                (入, 出, 入 + 出)
            }
            "gemini" => {
                let u = 响应体.get("usageMetadata");
                let 取 = |k: &str| {
                    u.and_then(|u| u.get(k))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0)
                };
                let (p, c, t) = (
                    取("promptTokenCount"),
                    取("candidatesTokenCount"),
                    取("totalTokenCount"),
                );
                (p, c, if t > 0 { t } else { p + c })
            }
            _ => {
                let u = 响应体.get("usage");
                let 取 = |k: &str| {
                    u.and_then(|u| u.get(k))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0)
                };
                (
                    取("prompt_tokens"),
                    取("completion_tokens"),
                    取("total_tokens"),
                )
            }
        }
    }

    /// 结构化输出：按配置注入 response_format。
    /// 配置值 "json"/"json_object" → JSON 模式；以 `{` 开头 → 当作完整 response_format 对象
    /// （如 {"type":"json_schema","json_schema":{...}}，供支持 strict schema 的 provider）。
    fn inject_response_format(&self, 请求体: &mut Value) {
        if let Some(rf) = self.配置.get("response_format") {
            let rf = rf.trim();
            if rf.is_empty() {
                return;
            }
            if rf == "json" || rf == "json_object" {
                请求体["response_format"] = json!({"type": "json_object"});
            } else if rf.starts_with('{') {
                if let Ok(v) = serde_json::from_str::<Value>(rf) {
                    请求体["response_format"] = v;
                }
            }
        }
    }

    /// 把配置里的 system 提示作为首条 system 消息插到 messages 最前面。
    /// 之前 set_config("system", ...) 只存进配置 map 却从不发出去 —— 系统提示
    /// 形同虚设。这里在构建请求体时统一注入（历史已含 system 时不重复）。
    fn inject_system_msg(&self, 消息列表: &mut Vec<Value>) {
        if let Some(系统) = self.配置.get("system") {
            if !系统.is_empty() {
                let 已有系统 = 消息列表
                    .first()
                    .and_then(|m| m.get("role"))
                    .and_then(|r| r.as_str())
                    == Some("system");
                if !已有系统 {
                    消息列表.insert(0, json!({ "role": "system", "content": 系统 }));
                }
            }
        }
    }

    /// 组装 OpenAI 规范格式消息列表（内部统一表示）：历史 + 可选新 user 消息 + 系统消息。
    /// 用户内容 可为字符串或多模态 content 数组（OpenAI 形状），其他提供商在各自
    /// 构建函数里再翻译。
    fn assemble_messages(&self, 用户内容: Option<Value>) -> Vec<Value> {
        let mut 消息列表 = self.历史.clone();
        if let Some(内容) = 用户内容 {
            消息列表.push(json!({
                "role": "user",
                "content": 内容
            }));
        }
        self.inject_system_msg(&mut 消息列表);
        消息列表
    }

    fn build_request_body(&self, 提示: &str, 流式: bool, 使用工具: bool) -> Value {
        self.build_request_body_with_content(Some(json!(提示)), 流式, 使用工具)
    }

    fn build_continue_request_body(&self, 使用工具: bool) -> Value {
        self.build_request_body_with_content(None, false, 使用工具)
    }

    /// 按提供商分支构造请求体。用户内容 为 None 表示 continue（历史已含最新消息）。
    fn build_request_body_with_content(
        &self,
        用户内容: Option<Value>,
        流式: bool,
        使用工具: bool,
    ) -> Value {
        let 消息列表 = self.assemble_messages(用户内容);
        let mut 请求体 = match self.提供商.as_str() {
            "anthropic" => self.build_anthropic_request_body(消息列表, 流式, 使用工具),
            "gemini" => self.build_gemini_request_body(消息列表, 使用工具),
            _ => self.build_openai_request_body(消息列表, 流式, 使用工具),
        };
        self.inject_extra_params(&mut 请求体);
        请求体
    }

    /// 逃生口：把 配置["extra_body"]（一个 JSON 对象）合进请求体顶层。
    ///
    /// 存在的理由是**每家都有自己的非标字段**，而我们不可能为每一个都开一个
    /// 配置项：Gemini 的内置搜索是 `tools:[{"google_search":{}}]`，百炼是
    /// `enable_search:true`，有的家还要 `reasoning_effort`。与其追着加，不如
    /// 给一个「你写什么就发什么」的口子。
    ///
    /// 合并规则里只有一条不显然：**两边都是数组时是追加，不是覆盖**。
    /// 因为 `tools` 这个键会撞——agent 注册的函数工具已经在里面了，如果
    /// extra_body 里的 google_search 直接盖掉，就是「开了联网搜索之后
    /// 所有自定义工具静默消失」。这种 bug 不报错，只表现为 agent 忽然不调
    /// 工具了，极难往这儿想。追加则两者共存，实测 Gemini 接受混合列表。
    fn inject_extra_params(&self, 请求体: &mut Value) {
        let Some(额外) = self.配置.get("extra_body") else {
            return;
        };
        let 额外 = 额外.trim();
        if 额外.is_empty() {
            return;
        }
        let Ok(Value::Object(附加)) = serde_json::from_str::<Value>(额外) else {
            return;
        };
        for (键, 值) in 附加 {
            match (请求体.get_mut(&键), &值) {
                (Some(Value::Array(原)), Value::Array(新)) => 原.extend(新.clone()),
                _ => 请求体[键] = 值,
            }
        }
    }

    fn dynamic_system(&self) -> Option<&str> {
        self.配置
            .get("system_dynamic")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
    }

    fn cancel_token_handle(&self) -> Option<i64> {
        self.配置
            .get("cancel_token")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&h| h > 0)
    }

    /// OpenAI chat completions 形状（现状路径，字段与插入顺序保持不变——磁带键稳定）。
    fn build_openai_request_body(
        &self,
        mut 消息列表: Vec<Value>,
        流式: bool,
        使用工具: bool,
    ) -> Value {
        if let Some(dyn_sys) = self.dynamic_system() {
            let has_sys = 消息列表
                .first()
                .and_then(|m| m.get("role"))
                .and_then(|r| r.as_str())
                == Some("system");
            if has_sys {
                if let Some(existing) = 消息列表[0].get("content").and_then(|c| c.as_str()) {
                    let merged = format!("{}\n\n{}", existing, dyn_sys);
                    消息列表[0]["content"] = json!(merged);
                }
            } else {
                消息列表.insert(0, json!({ "role": "system", "content": dyn_sys }));
            }
        }
        let mut 请求体 = json!({
            "model": self.模型,
            "messages": 消息列表,
            "temperature": self.配置.get("temperature")
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.7),
            "max_tokens": self.配置.get("max_tokens")
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(2000),
        });

        if 流式 {
            请求体["stream"] = json!(true);
        }

        if 使用工具 && !self.工具列表.is_empty() {
            请求体["tools"] = Value::Array(self.工具列表.clone());
            请求体["tool_choice"] = json!("auto");
        }
        self.inject_response_format(&mut 请求体);

        请求体
    }

    /// Anthropic Messages API 形状：顶层 model/max_tokens(必填)/messages/system(可选)/tools。
    /// system 不进 messages；user 多模态 image_url 块翻译为 image+source(url)。
    fn build_anthropic_request_body(
        &self,
        消息列表: Vec<Value>,
        流式: bool,
        使用工具: bool,
    ) -> Value {
        let (系统, mut 消息) = Self::to_anthropic_messages(&消息列表);
        let 开缓存 = self.prompt_cache_enabled();
        // 双断点提示缓存：
        //   断点 1：system 块 + 工具表末尾（静默前缀，跨多轮复用）
        //   断点 2：messages 末尾可标块（每轮仅增量 prefill 新增轮次）
        if 开缓存 {
            if let Some(最后) = 消息.last_mut() {
                match 最后.get_mut("content") {
                    Some(Value::String(s)) if !s.is_empty() => {
                        let 文本 = s.clone();
                        最后["content"] = json!([{
                            "type": "text",
                            "text": 文本,
                            "cache_control": {"type": "ephemeral"}
                        }]);
                    }
                    Some(Value::Array(arr)) => {
                        if let Some(Value::Object(obj)) = arr.last_mut() {
                            obj.insert("cache_control".into(), json!({"type": "ephemeral"}));
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut 请求体 = json!({
            "model": self.模型,
            "max_tokens": self.配置.get("max_tokens")
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(2000),
            "messages": 消息,
            "temperature": self.配置.get("temperature")
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.7),
        });
        let static_sys = 系统.as_deref().filter(|s| !s.is_empty());
        let dyn_sys = self.dynamic_system();
        match (static_sys, dyn_sys) {
            (Some(s), Some(d)) => {
                if 开缓存 {
                    请求体["system"] = json!([
                        {
                            "type": "text",
                            "text": s,
                            "cache_control": {"type": "ephemeral"}
                        },
                        {
                            "type": "text",
                            "text": d
                        }
                    ]);
                } else {
                    请求体["system"] = json!(format!("{}\n\n{}", s, d));
                }
            }
            (Some(s), None) => {
                if 开缓存 {
                    请求体["system"] = json!([{
                        "type": "text",
                        "text": s,
                        "cache_control": {"type": "ephemeral"}
                    }]);
                } else {
                    请求体["system"] = json!(s);
                }
            }
            (None, Some(d)) => {
                请求体["system"] = json!(d);
            }
            (None, None) => {}
        }
        if 流式 {
            请求体["stream"] = json!(true);
        }
        if 使用工具 && !self.工具列表.is_empty() {
            let mut 工具: Vec<Value> = self.工具列表.iter().map(Self::to_anthropic_tools).collect();
            if 开缓存 {
                if let Some(Value::Object(obj)) = 工具.last_mut() {
                    obj.insert("cache_control".into(), json!({"type": "ephemeral"}));
                }
            }
            请求体["tools"] = Value::Array(工具);
        }
        请求体
    }

    /// OpenAI 消息列表 → (顶层 system 文本, Anthropic messages)。
    /// system 消息抽到顶层；tool 结果 → user 的 tool_result 块；
    /// assistant tool_calls → tool_use 块。
    fn to_anthropic_messages(消息列表: &[Value]) -> (Option<String>, Vec<Value>) {
        let mut 系统: Option<String> = None;
        let mut 消息 = Vec::new();
        for m in 消息列表 {
            let 角色 = m.get("role").and_then(|r| r.as_str()).unwrap_or("user");
            match 角色 {
                "system" => {
                    let 文本 = m
                        .get("content")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string();
                    系统 = Some(match 系统 {
                        Some(旧) => format!("{}\n{}", 旧, 文本),
                        None => 文本,
                    });
                }
                "tool" => {
                    let id = m.get("tool_call_id").and_then(|v| v.as_str()).unwrap_or("");
                    let 内容 = m.get("content").cloned().unwrap_or(json!(""));
                    消息.push(json!({
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": id,
                            "content": 内容
                        }]
                    }));
                }
                "assistant" => {
                    let mut 块 = Vec::new();
                    if let Some(t) = m.get("content").and_then(|c| c.as_str()) {
                        if !t.is_empty() {
                            块.push(json!({"type": "text", "text": t}));
                        }
                    }
                    if let Some(调用列表) = m.get("tool_calls").and_then(|v| v.as_array()) {
                        for c in 调用列表 {
                            let id = c.get("id").cloned().unwrap_or(json!(""));
                            let 函数 = c.get("function");
                            let 名 = 函数
                                .and_then(|f| f.get("name"))
                                .cloned()
                                .unwrap_or(json!(""));
                            let 入参 = 函数
                                .and_then(|f| f.get("arguments"))
                                .and_then(|a| a.as_str())
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                .unwrap_or(json!({}));
                            块.push(json!({
                                "type": "tool_use",
                                "id": id,
                                "name": 名,
                                "input": 入参
                            }));
                        }
                    }
                    消息.push(json!({"role": "assistant", "content": 块}));
                }
                _ => {
                    let 内容 = m.get("content").cloned().unwrap_or(json!(""));
                    消息.push(json!({
                        "role": "user",
                        "content": Self::to_anthropic_user_content(内容)
                    }));
                }
            }
        }
        (系统, 消息)
    }

    /// user content 翻译：字符串原样；OpenAI 多模态数组 → Anthropic 块
    /// （text 原样，image_url → {"type":"image","source":{"type":"url","url":..}}）。
    fn to_anthropic_user_content(内容: Value) -> Value {
        match 内容 {
            Value::Array(块列表) => Value::Array(
                块列表
                    .into_iter()
                    .map(|块| {
                        let 类型 = 块.get("type").and_then(|t| t.as_str()).unwrap_or("");
                        if 类型 == "image_url" {
                            let url = 块
                                .get("image_url")
                                .and_then(|i| i.get("url"))
                                .and_then(|u| u.as_str())
                                .unwrap_or("");
                            json!({
                                "type": "image",
                                "source": {"type": "url", "url": url}
                            })
                        } else {
                            块
                        }
                    })
                    .collect(),
            ),
            其他 => 其他,
        }
    }

    /// OpenAI 工具定义 → Anthropic：{name, description, input_schema}。
    fn to_anthropic_tools(工具: &Value) -> Value {
        let f = 工具.get("function").unwrap_or(工具);
        json!({
            "name": f.get("name").cloned().unwrap_or(json!("")),
            "description": f.get("description").cloned().unwrap_or(json!("")),
            "input_schema": f.get("parameters").cloned()
                .unwrap_or(json!({"type": "object", "properties": {}}))
        })
    }

    /// Gemini generateContent 形状：顶层 contents/systemInstruction/generationConfig；
    /// 模型名在 URL 不在体内；assistant → "model"。
    fn build_gemini_request_body(&self, 消息列表: Vec<Value>, 使用工具: bool) -> Value {
        let (系统, 内容) = Self::to_gemini_contents(&消息列表);
        let mut 请求体 = json!({
            "contents": 内容,
            "generationConfig": {
                "temperature": self.配置.get("temperature")
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.7),
                "maxOutputTokens": self.配置.get("max_tokens")
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(2000),
            },
        });
        let combined_sys = match (
            系统.as_deref().filter(|s| !s.is_empty()),
            self.dynamic_system(),
        ) {
            (Some(s), Some(d)) => Some(format!("{}\n\n{}", s, d)),
            (Some(s), None) => Some(s.to_string()),
            (None, Some(d)) => Some(d.to_string()),
            (None, None) => None,
        };
        if let Some(s) = combined_sys {
            请求体["systemInstruction"] = json!({"parts": [{"text": s}]});
        }
        if 使用工具 && !self.工具列表.is_empty() {
            let 声明: Vec<Value> = self
                .工具列表
                .iter()
                .map(|t| {
                    let f = t.get("function").unwrap_or(t);
                    json!({
                        "name": f.get("name").cloned().unwrap_or(json!("")),
                        "description": f.get("description").cloned().unwrap_or(json!("")),
                        "parameters": f.get("parameters").cloned()
                            .unwrap_or(json!({"type": "object", "properties": {}}))
                    })
                })
                .collect();
            请求体["tools"] = json!([{"functionDeclarations": 声明}]);
        }
        请求体
    }

    /// OpenAI 消息列表 → (systemInstruction 文本, Gemini contents)。
    /// user→"user"、assistant→"model"；tool 结果 → functionResponse 部件。
    fn to_gemini_contents(消息列表: &[Value]) -> (Option<String>, Vec<Value>) {
        let mut 系统: Option<String> = None;
        let mut 内容列表 = Vec::new();
        for m in 消息列表 {
            let 角色 = m.get("role").and_then(|r| r.as_str()).unwrap_or("user");
            match 角色 {
                "system" => {
                    let 文本 = m
                        .get("content")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string();
                    系统 = Some(match 系统 {
                        Some(旧) => format!("{}\n{}", 旧, 文本),
                        None => 文本,
                    });
                }
                "tool" => {
                    let 名 = m.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
                    let 结果 = m.get("content").cloned().unwrap_or(json!(""));
                    内容列表.push(json!({
                        "role": "user",
                        "parts": [{
                            "functionResponse": {
                                "name": 名,
                                "response": {"result": 结果}
                            }
                        }]
                    }));
                }
                "assistant" => {
                    let mut 部件 =
                        Self::to_gemini_parts(m.get("content").cloned().unwrap_or(Value::Null));
                    if let Some(调用列表) = m.get("tool_calls").and_then(|v| v.as_array()) {
                        for c in 调用列表 {
                            let 函数 = c.get("function");
                            let 名 = 函数
                                .and_then(|f| f.get("name"))
                                .cloned()
                                .unwrap_or(json!(""));
                            let 入参 = 函数
                                .and_then(|f| f.get("arguments"))
                                .and_then(|a| a.as_str())
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                .unwrap_or(json!({}));
                            部件.push(json!({"functionCall": {"name": 名, "args": 入参}}));
                        }
                    }
                    内容列表.push(json!({"role": "model", "parts": 部件}));
                }
                _ => {
                    内容列表.push(json!({
                        "role": "user",
                        "parts": Self::to_gemini_parts(
                            m.get("content").cloned().unwrap_or(json!(""))
                        )
                    }));
                }
            }
        }
        (系统, 内容列表)
    }

    /// content → Gemini parts：字符串 → [{text}]；OpenAI 多模态数组 →
    /// text → {text}，image_url → {file_data:{file_uri}}。
    fn to_gemini_parts(内容: Value) -> Vec<Value> {
        match 内容 {
            Value::String(s) => {
                if s.is_empty() {
                    vec![]
                } else {
                    vec![json!({"text": s})]
                }
            }
            Value::Array(块列表) => 块列表
                .into_iter()
                .filter_map(|块| {
                    let 类型 = 块.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    match 类型 {
                        "text" => {
                            Some(json!({"text": 块.get("text").cloned().unwrap_or(json!(""))}))
                        }
                        "image_url" => {
                            let url = 块
                                .get("image_url")
                                .and_then(|i| i.get("url"))
                                .and_then(|u| u.as_str())
                                .unwrap_or("")
                                .to_string();
                            Some(json!({"file_data": {"file_uri": url}}))
                        }
                        _ => None,
                    }
                })
                .collect(),
            _ => vec![],
        }
    }

    /// 按提供商决定端点 + 鉴权头：
    /// openai: Authorization: Bearer <key>
    /// anthropic: x-api-key: <key> + anthropic-version: 2023-06-01
    /// gemini: x-goog-api-key: <key>
    fn send_request_body(&self, 请求体: Value) -> Result<reqwest::blocking::Response, String> {
        let mut timeout = std::time::Duration::from_secs(
            self.配置
                .get("timeout_secs")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(180),
        );
        if let Some(tok) = self.cancel_token_handle() {
            if crate::stdlib::cancel_ffi::is_token_cancelled(tok) {
                let reason = crate::stdlib::cancel_ffi::token_reason(tok);
                return Err(format!("请求已取消: {}", reason));
            }
            if let Some(rem_ms) = crate::stdlib::cancel_ffi::token_remaining_ms(tok) {
                if rem_ms == 0 {
                    return Err("请求已取消: timeout".to_string());
                }
                let rem = std::time::Duration::from_millis(rem_ms);
                if rem < timeout {
                    timeout = rem;
                }
            }
        }
        // reqwest blocking Client::new() 默认 30s 总超时 —— reasoning 模型答长问题
        // 轻松超过（症状：error sending request）。默认放宽到 180s，可用
        // 设置配置(会话, "timeout_secs", "N") 调整。
        let 客户端 = crate::io::tls_client::build_http_client()
            .timeout(timeout)
            .build()
            .map_err(|e| format!("HTTP客户端构建失败: {}", e))?;
        let mut 请求构建器 = 客户端
            .post(self.request_endpoint())
            .header("Content-Type", "application/json");

        match self.提供商.as_str() {
            "anthropic" => {
                if let Some(ref 密钥) = self.密钥 {
                    请求构建器 = 请求构建器.header("x-api-key", 密钥.as_str());
                }
                请求构建器 = 请求构建器.header("anthropic-version", "2023-06-01");
            }
            "gemini" => {
                if let Some(ref 密钥) = self.密钥 {
                    请求构建器 = 请求构建器.header("x-goog-api-key", 密钥.as_str());
                }
            }
            _ => {
                if let Some(ref 密钥) = self.密钥 {
                    请求构建器 = 请求构建器.header("Authorization", format!("Bearer {}", 密钥));
                }
            }
        }

        let 响应 = 请求构建器.json(&请求体).send().map_err(|e| {
            let 根因 = e
                .source()
                .map(|s| format!("（根因: {}）", s))
                .unwrap_or_default();
            format!("HTTP请求失败: {}{}", e, 根因)
        })?;

        if !响应.status().is_success() {
            let 状态码 = 响应.status();
            let 错误文本 = 响应
                .text()
                .unwrap_or_else(|_| "无法读取错误响应".to_string());
            return Err(format!("API返回错误 {}: {}", 状态码, 错误文本));
        }

        Ok(响应)
    }

    /// 会话嵌入 URL：OpenAI 兼容 base + /embeddings。base 已带 /embeddings 原样；
    /// /chat/completions 结尾则替换为 /embeddings（允许用同一 chat 端点建嵌入会话）。
    fn embed_endpoint(&self) -> String {
        let 基 = self.端点.trim_end_matches('/');
        if 基.ends_with("/embeddings") {
            基.to_string()
        } else if let Some(前缀) = 基.strip_suffix("/chat/completions") {
            format!("{}/embeddings", 前缀)
        } else {
            format!("{}/embeddings", 基)
        }
    }

    /// 文本嵌入：POST {base}/embeddings，请求体 `{"model":模型,"input":文本}`，
    /// 取 data[0].embedding（OpenAI 兼容形状：openai / aliyun compatible-mode / 等）。
    /// model 用会话模型 —— 建嵌入会话时传嵌入模型（如 text-embedding-v4）。
    /// 只读会话（不写历史、不动预算）。返回 f64 向量。
    ///
    /// 与 请求响应 一样夹一层**磁带（录制/回放/缓存）**：键 = 请求体 {"model","input"}
    /// 的哈希（复用 磁带::请求键），REPLAY/CACHE/RECORD 三开关语义完全一致。
    /// 没这层，课堂离线回放（QI_LLM_REPLAY=1 + 假 URL/KEY）就会真上网而废掉。
    fn embed(&self, 文本: &str) -> Result<Vec<f64>, String> {
        let 请求体 = json!({ "model": self.模型, "input": 文本 });
        let 响应体 = self.embed_request_response(请求体)?;
        Self::parse_embed_response(&响应体)
    }

    /// 嵌入请求→响应体 Value，中间夹磁带闸（开关语义与非流式 请求响应 完全一致）：
    /// - QI_LLM_REPLAY=1：不打 API，按请求哈希从磁带取（miss → Err）；
    /// - QI_LLM_CACHE=1：命中磁带直接返回，未命中真调并写回；
    /// - QI_LLM_RECORD=1：总是真调，落磁带。
    /// 磁带文件由 QI_LLM_TAPE 指定（与对话共用同一文件；嵌入请求体不含 messages，
    /// 键空间自然与对话隔离，不会撞键）。
    fn embed_request_response(&self, 请求体: Value) -> Result<Value, String> {
        let 键 = 磁带::request_key(&请求体);
        let 回放 = env_flag_enabled(&["QI_LLM_REPLAY"]);
        let 缓存 = env_flag_enabled(&["QI_LLM_CACHE"]);
        let 录制 = env_flag_enabled(&["QI_LLM_RECORD"]);

        if 回放 || 缓存 {
            if let Some(v) = 磁带::get_compat(&请求体, "") {
                return Ok(v);
            }
            if 回放 {
                return Err(format!(
                    "嵌入磁带回放未命中(QI_LLM_REPLAY)：无此请求的录制。键={}。先用 QI_LLM_RECORD=1 录制。",
                    &键[..键.len().min(16)]
                ));
            }
            // 缓存模式 miss：继续真调，下面会写回
        }

        let 响应体 = self.send_embed_request(请求体)?;

        if 录制 || 缓存 {
            磁带::put(&键, &响应体);
        }
        Ok(响应体)
    }

    /// 真打网络：POST {base}/embeddings（OpenAI 兼容），返回响应体 Value。
    fn send_embed_request(&self, 请求体: Value) -> Result<Value, String> {
        let 超时秒 = self
            .配置
            .get("timeout_secs")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(180);
        let 客户端 = crate::io::tls_client::build_http_client()
            .timeout(std::time::Duration::from_secs(超时秒))
            .build()
            .map_err(|e| format!("HTTP客户端构建失败: {}", e))?;
        let mut 请求构建器 = 客户端
            .post(self.embed_endpoint())
            .header("Content-Type", "application/json");
        if let Some(ref 密钥) = self.密钥 {
            请求构建器 = 请求构建器.header("Authorization", format!("Bearer {}", 密钥));
        }
        let 响应 = 请求构建器.json(&请求体).send().map_err(|e| {
            let 根因 = e
                .source()
                .map(|s| format!("（根因: {}）", s))
                .unwrap_or_default();
            format!("HTTP请求失败: {}{}", e, 根因)
        })?;
        if !响应.status().is_success() {
            let 状态码 = 响应.status();
            let 错误文本 = 响应
                .text()
                .unwrap_or_else(|_| "无法读取错误响应".to_string());
            return Err(format!("嵌入API返回错误 {}: {}", 状态码, 错误文本));
        }
        响应.json().map_err(|e| format!("嵌入响应解析失败: {}", e))
    }

    /// 解析嵌入响应体 → f64 向量：取 data[0].embedding。缺字段/含非数值 → Err。
    fn parse_embed_response(体: &Value) -> Result<Vec<f64>, String> {
        let 向量 = 体
            .get("data")
            .and_then(|d| d.get(0))
            .and_then(|e| e.get("embedding"))
            .and_then(|v| v.as_array())
            .ok_or_else(|| "嵌入响应缺少 data[0].embedding".to_string())?;
        let mut 结果 = Vec::with_capacity(向量.len());
        for x in 向量 {
            结果.push(x.as_f64().ok_or_else(|| "嵌入向量含非数值".to_string())?);
        }
        Ok(结果)
    }

    /// 提取 assistant 消息并归一化为 OpenAI 消息形状（content 文本 + tool_calls），
    /// 下游（提取文本/工具派发/历史）无需感知提供商差异。
    fn extract_message(&self, 响应体: &Value) -> Result<Value, String> {
        match self.提供商.as_str() {
            "anthropic" => Self::extract_anthropic_message(响应体),
            "gemini" => Self::extract_gemini_message(响应体),
            _ => 响应体
                .get("choices")
                .and_then(|choices| choices.get(0))
                .and_then(|choice| choice.get("message"))
                .cloned()
                .ok_or_else(|| "响应格式错误：无法提取 message".to_string()),
        }
    }

    /// Anthropic 响应：content 是块数组，text 块拼文本，tool_use 块 → tool_calls。
    fn extract_anthropic_message(响应体: &Value) -> Result<Value, String> {
        let 块列表 = 响应体
            .get("content")
            .and_then(|c| c.as_array())
            .ok_or_else(|| "响应格式错误：无法提取 content 块".to_string())?;
        let mut 文本 = String::new();
        let mut 调用 = Vec::new();
        for 块 in 块列表 {
            match 块.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "text" => 文本.push_str(块.get("text").and_then(|t| t.as_str()).unwrap_or("")),
                "tool_use" => {
                    let 入参 = 块.get("input").cloned().unwrap_or(json!({}));
                    调用.push(json!({
                        "id": 块.get("id").cloned().unwrap_or(json!("")),
                        "type": "function",
                        "function": {
                            "name": 块.get("name").cloned().unwrap_or(json!("")),
                            "arguments": 入参.to_string()
                        }
                    }));
                }
                _ => {}
            }
        }
        let mut 消息 = json!({"role": "assistant"});
        消息["content"] = if 文本.is_empty() && !调用.is_empty() {
            Value::Null
        } else {
            json!(文本)
        };
        if !调用.is_empty() {
            消息["tool_calls"] = Value::Array(调用);
        }
        Ok(消息)
    }

    /// Gemini 响应：candidates[0].content.parts，text 拼文本，functionCall → tool_calls。
    fn extract_gemini_message(响应体: &Value) -> Result<Value, String> {
        let 部件列表 = 响应体
            .get("candidates")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
            .ok_or_else(|| "响应格式错误：无法提取 candidates".to_string())?;
        let mut 文本 = String::new();
        let mut 调用 = Vec::new();
        for (序, 部件) in 部件列表.iter().enumerate() {
            if let Some(t) = 部件.get("text").and_then(|t| t.as_str()) {
                文本.push_str(t);
            }
            if let Some(fc) = 部件.get("functionCall") {
                let 入参 = fc.get("args").cloned().unwrap_or(json!({}));
                调用.push(json!({
                    "id": format!("call_{}", 序),
                    "type": "function",
                    "function": {
                        "name": fc.get("name").cloned().unwrap_or(json!("")),
                        "arguments": 入参.to_string()
                    }
                }));
            }
        }
        let mut 消息 = json!({"role": "assistant"});
        消息["content"] = if 文本.is_empty() && !调用.is_empty() {
            Value::Null
        } else {
            json!(文本)
        };
        if !调用.is_empty() {
            消息["tool_calls"] = Value::Array(调用);
        }
        Ok(消息)
    }

    fn extract_text(消息: &Value) -> Result<String, String> {
        Ok(消息
            .get("content")
            .and_then(|content| content.as_str())
            .unwrap_or("")
            .to_string())
    }

    /// 请求→响应体 Value，中间夹一层**磁带（录制/回放）**：
    /// - QI_LLM_REPLAY=1：不打 API，按请求哈希从磁带取缓存响应（miss → Err）。
    ///   让 agent 代码可确定性、离线、免费地跑测试/CI。
    /// - QI_LLM_CACHE=1：命中磁带则直接返回（省重复计费），未命中真调 API 并写回磁带。
    /// - QI_LLM_RECORD=1：总是真调 API，把 请求→响应 落磁带（供日后回放）。
    /// 磁带文件路径由 QI_LLM_TAPE 指定（默认 ./llm_tape.json）。流式走同一磁带文件，
    /// 但键加 "stream:" 前缀、值存内容块列表（见 打开流带磁带 / 流式磁带落盘）。
    fn request_response(&self, 请求体: Value) -> Result<Value, String> {
        let 键 = 磁带::request_key(&请求体);
        let 回放 = env_flag_enabled(&["QI_LLM_REPLAY"]);
        let 缓存 = env_flag_enabled(&["QI_LLM_CACHE"]);
        let 录制 = env_flag_enabled(&["QI_LLM_RECORD"]);

        if 回放 || 缓存 {
            if let Some(v) = 磁带::get_compat(&请求体, "") {
                return Ok(v);
            }
            if 回放 {
                return Err(format!(
                    "磁带回放未命中(QI_LLM_REPLAY)：无此请求的录制。键={}。先用 QI_LLM_RECORD=1 录制。",
                    &键[..键.len().min(16)]
                ));
            }
            // 缓存模式 miss：继续真调，下面会写回
        }

        let 响应体: Value = self
            .send_request_body(请求体)?
            .json()
            .map_err(|e| format!("解析响应失败: {}", e))?;

        if 录制 || 缓存 {
            磁带::put(&键, &响应体);
        }
        Ok(响应体)
    }

    /// 发送HTTP请求到LLM API（&mut：顺带记录本次 token 用量）
    fn call_api(&mut self, 提示: &str) -> Result<String, String> {
        self.check_budget()?;
        let 请求体 = self.build_request_body(提示, false, false);
        let 响应体 = self.request_response(请求体)?;

        self.record_response_usage(&响应体);
        let 消息 = self.extract_message(&响应体)?;
        Self::extract_text(&消息)
    }

    /// 一次请求多个候选回答（OpenAI 的 `n` 参数），返回全部候选的 content 文本。
    ///
    /// Provider 差别与计费含义：
    /// - openai 家族（默认分支）：请求体带 `"n": n`，服务端一次采样 n 个 choices，
    ///   prompt tokens 只计一次、completion tokens 按候选累加 —— 最省钱的形态。
    /// - anthropic / gemini 没有 n 语义：退化为**串行调 n 次**（各次独立采样）凑齐
    ///   数组，计费等于 n 次完整请求（prompt tokens 也乘 n），耗时线性叠加。
    ///
    /// 只负责取候选，不写历史 —— 历史语义由 FFI 层统一处理（只第一个候选入历史）。
    fn call_multi_candidate_api(&mut self, 提示: &str, n: i64) -> Result<Vec<String>, String> {
        let n = n.max(1);
        match self.提供商.as_str() {
            "anthropic" | "gemini" => {
                // 无 n 语义的提供商：串行 n 次独立采样（每次各自过预算闸并记账）。
                let mut 候选列表 = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    候选列表.push(self.call_api(提示)?);
                }
                Ok(候选列表)
            }
            _ => {
                self.check_budget()?;
                let mut 请求体 = self.build_request_body(提示, false, false);
                请求体["n"] = json!(n);
                let 响应体 = self.request_response(请求体)?;

                self.record_response_usage(&响应体);
                Self::extract_all_candidates(&响应体)
            }
        }
    }

    /// 解析 OpenAI 响应的**全部** choices（对话多候选专用，不再只看 choices[0]）：
    /// 每个 choice 取 message.content 文本；content 为 null（如纯 tool_calls）取空串。
    fn extract_all_candidates(响应体: &Value) -> Result<Vec<String>, String> {
        let choices = 响应体
            .get("choices")
            .and_then(|c| c.as_array())
            .ok_or_else(|| "响应格式错误：无法提取 choices".to_string())?;
        if choices.is_empty() {
            return Err("响应格式错误：choices 为空".to_string());
        }
        Ok(choices
            .iter()
            .map(|c| {
                c.get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect())
    }

    /// 多模态图像对话：文本 + 单图 URL。内部以 OpenAI 多模态 content 数组为规范表示，
    /// 各提供商在 构建请求体带内容 分支里翻译形状。返回 (规范 user content, 回答文本)，
    /// user content 交由调用方入历史（后续追问带上下文）。
    fn call_vision_api(
        &mut self, 提示: &str, 图像URL: &str
    ) -> Result<(Value, String), String> {
        self.check_budget()?;
        let 用户内容 = json!([
            {"type": "text", "text": 提示},
            {"type": "image_url", "image_url": {"url": 图像URL}}
        ]);
        let 请求体 = self.build_request_body_with_content(Some(用户内容.clone()), false, false);
        let 响应体 = self.request_response(请求体)?;

        self.record_response_usage(&响应体);
        let 消息 = self.extract_message(&响应体)?;
        let 文本 = Self::extract_text(&消息)?;
        Ok((用户内容, 文本))
    }

    /// 带工具定义发送请求，返回完整 assistant message JSON（&mut：记录用量）
    fn call_tools_api(&mut self, 提示: &str) -> Result<Value, String> {
        self.check_budget()?;
        let 请求体 = self.build_request_body(提示, false, true);
        let 响应体 = self.request_response(请求体)?;

        self.record_response_usage(&响应体);
        self.extract_message(&响应体)
    }

    /// 继续工具对话，通常在添加 tool 结果后调用（&mut：记录用量）
    fn continue_tools_api(&mut self) -> Result<Value, String> {
        self.check_budget()?;
        let 请求体 = self.build_continue_request_body(true);
        let 响应体 = self.request_response(请求体)?;

        self.record_response_usage(&响应体);
        self.extract_message(&响应体)
    }
}

struct LlmStream {
    会话句柄: i64,
    提示: String,
    /// 真流有 HTTP 响应；磁带回放流没有（None），块在创建时灌入 待返回。
    响应: Option<reqwest::blocking::Response>,
    缓冲: String,
    待返回: VecDeque<String>,
    完成: bool,
    累计: String,
    // 流式 + 工具调用：带工具时把分块到达的 tool_calls 按 index 累积成 (id, name, arguments)；
    // 是续传 = 这条流是 tool 结果后的 continue（历史里已有 user 消息，不再重复 push）。
    带工具: bool,
    是续传: bool,
    工具分块: Vec<(String, String, String)>,
    // 流式磁带：磁带键 Some = 录制中（RECORD/CACHE 真调路径），读出的每个内容片段
    // 进 录制块，关流且读尽时整体落盘（见 流式磁带落盘）。回放流两者都不用。
    磁带键: Option<String>,
    录制块: Vec<String>,
    cancel_token: Option<i64>,
}

impl LlmStream {
    fn new(
        会话句柄: i64,
        提示: String,
        响应: Option<reqwest::blocking::Response>,
        带工具: bool,
        是续传: bool,
    ) -> Self {
        Self {
            会话句柄,
            提示,
            响应,
            缓冲: String::new(),
            待返回: VecDeque::new(),
            完成: false,
            累计: String::new(),
            带工具,
            是续传,
            工具分块: Vec::new(),
            磁带键: None,
            录制块: Vec::new(),
            cancel_token: None,
        }
    }

    /// 磁带回放流：不打 HTTP。录制的内容块整队灌入 待返回，工具分块直接恢复；
    /// 完成 置真 → 读取下个片段 逐块 pop，队列见底返回 None（与真流行为一致），
    /// 关流照常走 保存流历史（多轮课件的会话历史不断裂）。
    fn new_replay(
        会话句柄: i64,
        提示: String,
        块列表: Vec<String>,
        工具调用: Vec<(String, String, String)>,
        带工具: bool,
        是续传: bool,
    ) -> Self {
        let mut 流 = Self::new(会话句柄, 提示, None, 带工具, 是续传);
        流.待返回 = 块列表.into();
        流.工具分块 = 工具调用;
        流.完成 = true;
        流
    }

    fn read_next_chunk(&mut self) -> Result<Option<String>, String> {
        loop {
            if self
                .cancel_token
                .is_some_and(crate::stdlib::cancel_ffi::is_token_cancelled)
            {
                self.完成 = true;
                return Ok(None);
            }
            if let Some(片段) = self.待返回.pop_front() {
                self.累计.push_str(&片段);
                if self.磁带键.is_some() {
                    self.录制块.push(片段.clone());
                }
                return Ok(Some(片段));
            }

            if self.完成 {
                return Ok(None);
            }

            let 响应 = match self.响应.as_mut() {
                Some(响应) => 响应,
                None => {
                    // 回放流无 HTTP 响应；正常情况下 完成 已为真，不会走到这。
                    self.完成 = true;
                    return Ok(None);
                }
            };

            let mut 字节 = [0u8; 4096];
            let 数量 = 响应
                .read(&mut 字节)
                .map_err(|e| format!("读取流失败: {}", e))?;

            if 数量 == 0 {
                self.完成 = true;
                return Ok(None);
            }

            self.缓冲.push_str(&String::from_utf8_lossy(&字节[..数量]));
            self.parse_buffer();
        }
    }

    fn find_sse_delimiter(文本: &str) -> Option<(usize, usize)> {
        let 双换行 = 文本.find("\n\n").map(|pos| (pos, 2));
        let 双回车换行 = 文本.find("\r\n\r\n").map(|pos| (pos, 4));
        match (双换行, 双回车换行) {
            (Some(a), Some(b)) => Some(if a.0 < b.0 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn parse_buffer(&mut self) {
        while let Some((位置, 分隔长度)) = Self::find_sse_delimiter(&self.缓冲) {
            let 事件 = self.缓冲[..位置].to_string();
            self.缓冲.drain(..位置 + 分隔长度);

            let mut 数据 = String::new();
            for 行 in 事件.lines() {
                let 去空白 = 行.trim_start();
                if let Some(内容) = 去空白.strip_prefix("data:") {
                    数据.push_str(内容.trim());
                }
            }

            if 数据.is_empty() {
                continue;
            }

            if 数据 == "[DONE]" {
                self.完成 = true;
                continue;
            }

            if let Ok(JSON) = serde_json::from_str::<Value>(&数据) {
                let delta = JSON
                    .get("choices")
                    .and_then(|choices| choices.get(0))
                    .and_then(|choice| choice.get("delta"));

                if let Some(内容) = delta
                    .and_then(|d| d.get("content"))
                    .and_then(|content| content.as_str())
                {
                    if !内容.is_empty() {
                        self.待返回.push_back(内容.to_string());
                    }
                }

                // 流式 tool_calls 是增量的：第一块给 index/id/name，后续块拼 arguments。
                // 按 index 累积进 工具分块，结束后由 组装助手消息 拼成完整 assistant 消息。
                if let Some(数组) = delta
                    .and_then(|d| d.get("tool_calls"))
                    .and_then(|v| v.as_array())
                {
                    for tc in 数组 {
                        let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        while self.工具分块.len() <= idx {
                            self.工具分块
                                .push((String::new(), String::new(), String::new()));
                        }
                        if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                            if !id.is_empty() {
                                self.工具分块[idx].0 = id.to_string();
                            }
                        }
                        if let Some(函数) = tc.get("function") {
                            if let Some(名) = 函数.get("name").and_then(|v| v.as_str()) {
                                if !名.is_empty() {
                                    self.工具分块[idx].1 = 名.to_string();
                                }
                            }
                            if let Some(参) = 函数.get("arguments").and_then(|v| v.as_str()) {
                                self.工具分块[idx].2.push_str(参);
                            }
                        }
                    }
                }
            }
        }
    }

    /// 把累积的内容 + 工具分块拼成完整 assistant 消息（OpenAI 格式），供上层派发工具/入历史。
    fn assemble_assistant_msg(&self) -> Value {
        let mut 消息 = json!({ "role": "assistant" });
        if self.累计.is_empty() {
            消息["content"] = Value::Null;
        } else {
            消息["content"] = json!(self.累计);
        }
        if !self.工具分块.is_empty() {
            let 调用: Vec<Value> = self
                .工具分块
                .iter()
                .map(|(id, 名, 参)| {
                    json!({
                        "id": id,
                        "type": "function",
                        "function": { "name": 名, "arguments": 参 }
                    })
                })
                .collect();
            消息["tool_calls"] = Value::Array(调用);
        }
        消息
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReliableStreamResolution {
    待定,
    已提交,
    已放弃,
}

struct ReliableStreamMeta {
    下个序号: i64,
    状态: String,
    终止: bool,
    决议: ReliableStreamResolution,
    文本: String,
    工具分块: Vec<(String, String, String)>,
    用量: Option<(i64, i64, i64)>,
}

struct ReliableStream {
    会话句柄: i64,
    打开时历史版本: i64,
    待提交消息: Vec<Value>,
    接收器: crossbeam::channel::Receiver<String>,
    发送器: crossbeam::channel::Sender<String>,
    发送锁: Mutex<()>,
    已取消: AtomicBool,
    元数据: Mutex<ReliableStreamMeta>,
}

impl ReliableStream {
    fn new(
        会话句柄: i64, 打开时历史版本: i64, 待提交消息: Vec<Value>
    ) -> Arc<Self> {
        let (发送器, 接收器) = crossbeam::channel::bounded(64);
        Arc::new(Self {
            会话句柄,
            打开时历史版本,
            待提交消息,
            接收器,
            发送器,
            发送锁: Mutex::new(()),
            已取消: AtomicBool::new(false),
            元数据: Mutex::new(ReliableStreamMeta {
                下个序号: 1,
                状态: "opening".to_string(),
                终止: false,
                决议: ReliableStreamResolution::待定,
                文本: String::new(),
                工具分块: Vec::new(),
                用量: None,
            }),
        })
    }

    fn send_event(&self, 类型: &str, 载荷: Value, 终止状态: Option<&str>) -> bool {
        let _发送守卫 = self.发送锁.lock().unwrap();
        let 事件 = {
            let mut 元数据 = self.元数据.lock().unwrap();
            if 元数据.终止 {
                return false;
            }
            if let Some(状态) = 终止状态 {
                元数据.终止 = true;
                元数据.状态 = 状态.to_string();
            } else if 类型 == "response.started" {
                元数据.状态 = "streaming".to_string();
            }
            let 序号 = 元数据.下个序号;
            元数据.下个序号 += 1;
            json!({"version": 2, "seq": 序号, "type": 类型, "payload": 载荷}).to_string()
        };
        self.发送器.send(事件).is_ok()
    }

    fn send_terminal_async(
        self: &Arc<Self>, 类型: &'static str, 载荷: Value, 状态: &'static str
    ) {
        let 流 = self.clone();
        thread::spawn(move || {
            let _ = 流.send_event(类型, 载荷, Some(状态));
        });
    }

    fn accum_text(&self, 文本: &str) {
        self.元数据.lock().unwrap().文本.push_str(文本);
    }

    fn accum_tool(&self, tc: &Value) -> Value {
        let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let mut 元数据 = self.元数据.lock().unwrap();
        while 元数据.工具分块.len() <= idx {
            元数据
                .工具分块
                .push((String::new(), String::new(), String::new()));
        }
        let (id, 名, 参数) = &mut 元数据.工具分块[idx];
        if let Some(v) = tc.get("id").and_then(Value::as_str) {
            if !v.is_empty() {
                *id = v.to_string();
            }
        }
        let 参数增量 = tc
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(v) = tc
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
        {
            if !v.is_empty() {
                *名 = v.to_string();
            }
        }
        参数.push_str(参数增量);
        json!({
            "index": idx,
            "id": id,
            "name": 名,
            "arguments_delta": 参数增量
        })
    }

    fn set_usage(&self, 用量: (i64, i64, i64)) {
        self.元数据.lock().unwrap().用量 = Some(用量);
    }

    fn assemble_assistant_msg_from_meta(元数据: &ReliableStreamMeta) -> Value {
        let mut 消息 = json!({"role": "assistant"});
        消息["content"] = if 元数据.文本.is_empty() && !元数据.工具分块.is_empty() {
            Value::Null
        } else {
            json!(元数据.文本)
        };
        if !元数据.工具分块.is_empty() {
            消息["tool_calls"] = Value::Array(
                元数据
                    .工具分块
                    .iter()
                    .map(|(id, 名, 参数)| {
                        json!({
                            "id": id,
                            "type": "function",
                            "function": {"name": 名, "arguments": 参数}
                        })
                    })
                    .collect(),
            );
        }
        消息
    }

    fn snapshot(&self) -> Value {
        let 元数据 = self.元数据.lock().unwrap();
        json!({
            "version": 2,
            "state": 元数据.状态,
            "terminal": 元数据.终止,
            "cancel_requested": self.已取消.load(Ordering::Acquire),
            "committed": 元数据.决议 == ReliableStreamResolution::已提交,
            "aborted": 元数据.决议 == ReliableStreamResolution::已放弃,
            "history_revision": self.打开时历史版本,
            "text": 元数据.文本,
            "usage": 元数据.用量.map(|(p, c, t)| json!({
                "prompt_tokens": p, "completion_tokens": c, "total_tokens": t
            })).unwrap_or(Value::Null)
        })
    }
}

fn reliable_stream_err(流: &Arc<ReliableStream>, 代码: &str, 消息: impl Into<String>) {
    流.send_event(
        "error",
        json!({"code": 代码, "message": 消息.into()}),
        Some("error"),
    );
}

fn handle_openai_sse_event(
    流: &Arc<ReliableStream>, 数据: &str, 已完成选择: &mut bool
) -> bool {
    if 数据 == "[DONE]" {
        if !*已完成选择 {
            reliable_stream_err(
                流,
                "missing_finish_state",
                "收到 [DONE]，但没有完成的 choice/finish_reason",
            );
            return true;
        }
        let 用量未知 = 流.元数据.lock().unwrap().用量.is_none();
        if 用量未知 {
            流.send_event("usage", json!({"status": "usage_unknown"}), None);
        }
        流.send_event("response.completed", json!({}), Some("completed"));
        return true;
    }

    let 帧: Value = match serde_json::from_str(数据) {
        Ok(v) => v,
        Err(e) => {
            reliable_stream_err(流, "invalid_sse_json", format!("无效 SSE JSON: {}", e));
            return true;
        }
    };
    if let Some(错误) = 帧.get("error") {
        reliable_stream_err(流, "provider_error", 错误.to_string());
        return true;
    }
    if let Some(用量值) = 帧.get("usage").filter(|v| !v.is_null()) {
        let p = 用量值
            .get("prompt_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let c = 用量值
            .get("completion_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let t = 用量值
            .get("total_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(p + c);
        流.set_usage((p, c, t));
        流.send_event(
            "usage",
            json!({"status": "known", "prompt_tokens": p, "completion_tokens": c, "total_tokens": t}),
            None,
        );
    }
    if let Some(选择) = 帧.get("choices").and_then(Value::as_array) {
        for choice in 选择 {
            if choice.get("finish_reason").is_some_and(|v| !v.is_null()) {
                *已完成选择 = true;
            }
            if let Some(delta) = choice.get("delta") {
                if let Some(文本) = delta.get("content").and_then(Value::as_str) {
                    if !文本.is_empty() {
                        流.accum_text(文本);
                        流.send_event("text.delta", json!({"text": 文本}), None);
                    }
                }
                if let Some(工具) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in 工具 {
                        let 载荷 = 流.accum_tool(tc);
                        流.send_event("tool_call.delta", 载荷, None);
                    }
                }
            }
        }
    }
    false
}

fn run_reliable_stream_worker(流: Arc<ReliableStream>, 会话: LlmSession, 请求体: Value) {
    let cancel_tok = 会话.cancel_token_handle();
    if let Some(tok) = cancel_tok {
        if crate::stdlib::cancel_ffi::is_token_cancelled(tok) {
            流.已取消.store(true, Ordering::Release);
            let reason = crate::stdlib::cancel_ffi::token_reason(tok);
            流.send_event("cancelled", json!({"reason": reason}), Some("cancelled"));
            return;
        }
    }
    let mut 响应 = match 会话.send_request_body(请求体) {
        Ok(v) => v,
        Err(e) => {
            if !流.已取消.load(Ordering::Acquire) {
                reliable_stream_err(&流, "transport_error", e);
            }
            return;
        }
    };
    if 流.已取消.load(Ordering::Acquire) {
        return;
    }
    流.send_event(
        "response.started",
        json!({"status": 响应.status().as_u16()}),
        None,
    );

    let mut 缓冲 = String::new();
    let mut 已完成选择 = false;
    loop {
        if 流.已取消.load(Ordering::Acquire) {
            return;
        }
        if let Some(tok) = cancel_tok {
            if crate::stdlib::cancel_ffi::is_token_cancelled(tok) {
                流.已取消.store(true, Ordering::Release);
                let reason = crate::stdlib::cancel_ffi::token_reason(tok);
                流.send_event("cancelled", json!({"reason": reason}), Some("cancelled"));
                return;
            }
        }
        let mut 字节 = [0u8; 4096];
        let 数量 = match 响应.read(&mut 字节) {
            Ok(n) => n,
            Err(e) => {
                if !流.已取消.load(Ordering::Acquire) {
                    reliable_stream_err(&流, "transport_error", format!("读取流失败: {}", e));
                }
                return;
            }
        };
        if 数量 == 0 {
            break;
        }
        缓冲.push_str(&String::from_utf8_lossy(&字节[..数量]));
        while let Some((位置, 分隔长度)) = LlmStream::find_sse_delimiter(&缓冲) {
            let 事件 = 缓冲[..位置].to_string();
            缓冲.drain(..位置 + 分隔长度);
            let mut 数据 = String::new();
            for 行 in 事件.lines() {
                if let Some(内容) = 行.trim_start().strip_prefix("data:") {
                    if !数据.is_empty() {
                        数据.push('\n');
                    }
                    数据.push_str(内容.trim_start());
                }
            }
            if 数据.is_empty() {
                continue;
            }
            if handle_openai_sse_event(&流, &数据, &mut 已完成选择) {
                return;
            }
        }
    }
    if !流.已取消.load(Ordering::Acquire) {
        reliable_stream_err(&流, "unexpected_eof", "流在 [DONE] 前结束");
    }
}

fn to_c_str_ptr(文本: String) -> *mut c_char {
    // 去掉内部 NUL（与旧 CString 语义一致，避免 C 侧 strlen 截断歧义）
    if 文本.contains('\0') {
        crate::stdlib::qi_str::rc_cstr_from_string(文本.replace('\0', ""))
    } else {
        crate::stdlib::qi_str::rc_cstr_from_string(文本)
    }
}

fn sanitize_tool_name(名称: &str) -> String {
    if !名称.is_empty()
        && 名称
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return 名称.to_string();
    }

    let mut 安全名称 = String::from("qi_tool_");
    for 字节 in 名称.as_bytes() {
        安全名称.push_str(&format!("{:02x}", 字节));
    }
    安全名称
}

fn save_stream_history(流: &LlmStream) {
    let mut 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get_mut(&流.会话句柄) {
        if 流.带工具 {
            // 工具流：assistant 消息要带 tool_calls，否则后续 continue / tool 结果无法对齐。
            // 续传流历史里已有 user 消息，不再重复 push。
            if !流.是续传 {
                会话
                    .历史
                    .push(json!({ "role": "user", "content": 流.提示 }));
            }
            会话.历史.push(流.assemble_assistant_msg());
        } else {
            // 纯文本流（流式问）：只存内容。
            if 流.累计.is_empty() {
                return;
            }
            会话
                .历史
                .push(json!({ "role": "user", "content": 流.提示 }));
            会话
                .历史
                .push(json!({ "role": "assistant", "content": 流.累计 }));
        }
        会话.历史版本 += 1;
    }
}

// ── 流式磁带（三个流式入口共用） ──

/// 流式磁带键：请求键 已剔除 stream 字段，同一请求体的流式/非流式会同键——
/// 加 "stream:" 前缀把两个键空间隔离（非流式存整响应 JSON，流式存块列表）。
fn stream_tape_key(请求体: &Value) -> String {
    format!("stream:{}", 磁带::request_key(请求体))
}

/// 磁带值 → (内容块列表, 工具分块)。两种形状：
/// - 纯文本流：["块", ...]
/// - 工具流：{"chunks": [...], "tool_calls": [OpenAI tool_call, ...]}
fn parse_stream_tape_val(值: &Value) -> (Vec<String>, Vec<(String, String, String)>) {
    fn take_chunk(v: &Value) -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }
    match 值 {
        Value::Array(_) => (take_chunk(值), Vec::new()),
        Value::Object(m) => {
            let 块 = m.get("chunks").map(take_chunk).unwrap_or_default();
            let 调用 = m
                .get("tool_calls")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .map(|c| {
                            let 函数 = c.get("function");
                            (
                                c.get("id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                函数
                                    .and_then(|f| f.get("name"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                函数
                                    .and_then(|f| f.get("arguments"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            (块, 调用)
        }
        _ => (Vec::new(), Vec::new()),
    }
}

/// 打开流的磁带闸（与非流式 请求响应 的开关语义一致）：
/// - QI_LLM_REPLAY / QI_LLM_CACHE 命中 → 回放流，不打 HTTP；
/// - QI_LLM_REPLAY 未命中 → Err（含"磁带回放未命中"）；
/// - 否则真调 HTTP；QI_LLM_RECORD / QI_LLM_CACHE 下装上 磁带键，关流时落盘。
fn open_stream_with_tape(
    会话: &LlmSession,
    会话句柄: i64,
    提示: String,
    请求体: Value,
    带工具: bool,
    是续传: bool,
) -> Result<LlmStream, String> {
    let 键 = stream_tape_key(&请求体);
    let 回放 = env_flag_enabled(&["QI_LLM_REPLAY"]);
    let 缓存 = env_flag_enabled(&["QI_LLM_CACHE"]);
    let 录制 = env_flag_enabled(&["QI_LLM_RECORD"]);

    if let Some(tok) = 会话.cancel_token_handle() {
        if crate::stdlib::cancel_ffi::is_token_cancelled(tok) {
            return Err(format!(
                "请求已取消: {}",
                crate::stdlib::cancel_ffi::token_reason(tok)
            ));
        }
    }

    if 回放 || 缓存 {
        if let Some(值) = 磁带::get_compat(&请求体, "stream:") {
            let (块列表, 工具调用) = parse_stream_tape_val(&值);
            let mut 流 = LlmStream::new_replay(会话句柄, 提示, 块列表, 工具调用, 带工具, 是续传);
            流.cancel_token = 会话.cancel_token_handle();
            return Ok(流);
        }
        if 回放 {
            return Err(format!(
                "流式磁带回放未命中(QI_LLM_REPLAY)：无此请求的录制。键={}。先用 QI_LLM_RECORD=1 录制。",
                &键[..键.len().min(23)]
            ));
        }
        // 缓存模式 miss：继续真调，关流时写回
    }

    let 响应 = 会话.send_request_body(请求体)?;
    let mut 流 = LlmStream::new(会话句柄, 提示, Some(响应), 带工具, 是续传);
    流.cancel_token = 会话.cancel_token_handle();
    if 录制 || 缓存 {
        流.磁带键 = Some(键);
    }
    Ok(流)
}

/// 录制模式关流时把整条流落盘。只在流读尽（完成）时写——半途关流不录，
/// 避免磁带里存下截断的回答。纯文本流存块数组；工具流连 tool_calls 一起存，
/// 回放时 组装助手消息 / 保存流历史 才能复原完整 assistant 消息。
fn flush_stream_tape(流: &LlmStream) {
    let Some(键) = &流.磁带键 else { return };
    if !流.完成 {
        return;
    }
    let 值 = if 流.带工具 {
        let mut 对象 = json!({ "chunks": 流.录制块 });
        if let Some(调用) = 流.assemble_assistant_msg().get("tool_calls") {
            对象["tool_calls"] = 调用.clone();
        }
        对象
    } else {
        json!(流.录制块)
    };
    磁带::put(键, &值);
}

/// 创建LLM会话
///
/// 参数:
/// - endpoint: API端点 (如 "https://api.openai.com/v1/chat/completions")
/// - model: 模型名称 (如 "gpt-3.5-turbo")
/// - api_key: API密钥 (可选，传入空字符串表示不需要)
///
/// 返回: 会话句柄 (>0 成功, <0 失败)
#[no_mangle]
pub extern "C" fn qi_llm_create_session(
    endpoint: *const c_char,
    model: *const c_char,
    api_key: *const c_char,
) -> i64 {
    if endpoint.is_null() || model.is_null() {
        return -1;
    }

    unsafe {
        let 端点 = CStr::from_ptr(endpoint).to_string_lossy().to_string();
        let 模型 = CStr::from_ptr(model).to_string_lossy().to_string();
        let 密钥 = if api_key.is_null() {
            None
        } else {
            let key = CStr::from_ptr(api_key).to_string_lossy().to_string();
            if key.is_empty() {
                None
            } else {
                Some(key)
            }
        };

        let 会话 = LlmSession::new(端点, 模型, 密钥);

        let mut 计数器 = get_session_counter().lock().unwrap();
        *计数器 += 1;
        let 句柄 = *计数器;

        let mut 会话池 = get_session_pool().lock().unwrap();
        会话池.insert(句柄, 会话);

        句柄
    }
}

/// 发送消息到LLM
///
/// 参数:
/// - session_handle: 会话句柄
/// - prompt: 用户提示
///
/// 返回: LLM响应文本 (需要调用 qi_llm_free_string 释放)
#[no_mangle]
pub extern "C" fn qi_llm_chat(session_handle: i64, prompt: *const c_char) -> *mut c_char {
    if prompt.is_null() {
        return to_c_str_ptr("LLM调用失败: 提示为空".to_string());
    }

    let mut 会话池 = get_session_pool().lock().unwrap();

    if let Some(会话) = 会话池.get_mut(&session_handle) {
        unsafe {
            let 提示 = CStr::from_ptr(prompt).to_string_lossy().to_string();

            match 会话.call_api(&提示) {
                Ok(响应) => {
                    // 添加到历史
                    会话.历史.push(json!({
                        "role": "user",
                        "content": 提示.clone()
                    }));
                    会话.历史.push(json!({
                        "role": "assistant",
                        "content": 响应.clone()
                    }));
                    会话.历史版本 += 1;

                    return to_c_str_ptr(响应);
                }
                Err(错误) => {
                    let 错误信息 = format!("LLM调用失败: {}", 错误);
                    return to_c_str_ptr(错误信息);
                }
            }
        }
    }

    to_c_str_ptr("LLM调用失败: 无效会话句柄".to_string())
}

/// 一次请求多个候选回答（OpenAI 的 `n` 参数）
///
/// 参数:
/// - session_handle: 会话句柄
/// - prompt: 用户提示
/// - n: 候选个数（< 1 按 1 处理）
///
/// 返回: JSON 数组文本，每个元素是一个候选的 content 字符串
/// （需要调用 qi_llm_free_string 释放）；失败返回 "LLM调用失败: ..." 文本（非 JSON 数组）。
///
/// Provider 差别与计费含义：
/// - openai 家族：请求体带 `"n": n`，一次请求服务端采样 n 个候选，
///   prompt tokens 只计一次，completion tokens 按候选累加。
/// - anthropic / gemini 没有 n 语义：退化为**串行调 n 次**（各次独立采样），
///   计费等于 n 次完整请求（prompt tokens 也乘 n），耗时线性叠加。
///
/// 会话历史语义：多候选下历史只能走一条线 —— **只把第一个候选**作为 assistant
/// 消息追加进历史（连同 user 提示），其余候选只作为返回值交给调用方；
/// 否则历史就分叉了，后续对话无法确定接在哪个候选之后。
#[no_mangle]
pub extern "C" fn qi_llm_chat_choices(
    session_handle: i64,
    prompt: *const c_char,
    n: i64,
) -> *mut c_char {
    if prompt.is_null() {
        return to_c_str_ptr("LLM调用失败: 提示为空".to_string());
    }

    let mut 会话池 = get_session_pool().lock().unwrap();

    if let Some(会话) = 会话池.get_mut(&session_handle) {
        let 提示 = unsafe { CStr::from_ptr(prompt) }
            .to_string_lossy()
            .to_string();

        return match 会话.call_multi_candidate_api(&提示, n) {
            Ok(候选列表) => {
                // 只把第一个候选进历史（见函数文档），其余候选仅作返回值。
                会话.历史.push(json!({
                    "role": "user",
                    "content": 提示.clone()
                }));
                会话.历史.push(json!({
                    "role": "assistant",
                    "content": 候选列表[0].clone()
                }));
                会话.历史版本 += 1;

                to_c_str_ptr(serde_json::to_string(&候选列表).unwrap_or_else(|_| "[]".to_string()))
            }
            Err(错误) => to_c_str_ptr(format!("LLM调用失败: {}", 错误)),
        };
    }

    to_c_str_ptr("LLM调用失败: 无效会话句柄".to_string())
}

/// 按 Qi 数组内存布局（`[长度:i64][elem0:8字节]...`，浮点槽存 f64 位模式）
/// 分配一个浮点数组，经 qi_obj_alloc（带 RC header，rc=1 交出）。
/// 与 向量模块 FFI 的返回数组同构，QI_ARC=1 时 codegen 可正确回收。
fn new_float_array(元素: &[f64]) -> *mut u8 {
    use super::rc_obj::qi_obj_alloc;
    let n = 元素.len();
    let p = qi_obj_alloc(((n + 1) * 8) as i64);
    unsafe {
        *(p as *mut i64) = n as i64;
        std::ptr::copy_nonoverlapping(元素.as_ptr(), (p as *mut f64).add(1), n);
    }
    p
}

/// 文本嵌入：`大模型.嵌入(会话, 文本) : 数组<浮点数>`。
///
/// 走会话端点 base + /embeddings（OpenAI 兼容），model = 会话模型
/// （建嵌入会话时传嵌入模型，如 text-embedding-v4）。返回 Qi 浮点数组（rc=1 交出）。
/// 失败（空指针 / 无效会话 / 网络 / 解析）→ 空数组并发一次 stderr 日志，绝不崩。
#[no_mangle]
pub extern "C" fn qi_llm_embed(session_handle: i64, text: *const c_char) -> *mut u8 {
    if text.is_null() {
        eprintln!("[qi-llm] 嵌入失败: 文本为空指针");
        return new_float_array(&[]);
    }
    let 文本 = unsafe { CStr::from_ptr(text).to_string_lossy().to_string() };
    let 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get(&session_handle) {
        match 会话.embed(&文本) {
            Ok(v) => new_float_array(&v),
            Err(e) => {
                eprintln!("[qi-llm] 嵌入失败: {}", e);
                new_float_array(&[])
            }
        }
    } else {
        eprintln!("[qi-llm] 嵌入失败: 无效会话句柄 {}", session_handle);
        new_float_array(&[])
    }
}

/// 多模态图像对话：文本提示 + 单张图 URL。
///
/// 按会话 provider 构造带图消息（openai: image_url / anthropic: image+source.url /
/// gemini: file_data.file_uri）。返回回答文本（需 qi_llm_free_string 释放）。
#[no_mangle]
pub extern "C" fn qi_llm_chat_image(
    session_handle: i64,
    prompt: *const c_char,
    image_url: *const c_char,
) -> *mut c_char {
    if prompt.is_null() || image_url.is_null() {
        return to_c_str_ptr("LLM调用失败: 提示或图像URL为空".to_string());
    }

    let mut 会话池 = get_session_pool().lock().unwrap();

    if let Some(会话) = 会话池.get_mut(&session_handle) {
        unsafe {
            let 提示 = CStr::from_ptr(prompt).to_string_lossy().to_string();
            let 图像 = CStr::from_ptr(image_url).to_string_lossy().to_string();

            match 会话.call_vision_api(&提示, &图像) {
                Ok((用户内容, 响应)) => {
                    会话.历史.push(json!({
                        "role": "user",
                        "content": 用户内容
                    }));
                    会话.历史.push(json!({
                        "role": "assistant",
                        "content": 响应.clone()
                    }));
                    会话.历史版本 += 1;

                    return to_c_str_ptr(响应);
                }
                Err(错误) => {
                    return to_c_str_ptr(format!("LLM调用失败: {}", 错误));
                }
            }
        }
    }

    to_c_str_ptr("LLM调用失败: 无效会话句柄".to_string())
}

/// 打开 v2 OpenAI-compatible SSE 流。request_json 可传完整请求体，或传
/// {"prompt":"...","tools":true} 由 runtime 基于当前会话构造请求体。
#[no_mangle]
pub extern "C" fn qi_llm_stream_v2_open(session_handle: i64, request_json: *const c_char) -> i64 {
    if request_json.is_null() {
        return -1;
    }
    let 请求文本 = unsafe { CStr::from_ptr(request_json) }
        .to_string_lossy()
        .to_string();
    let 请求参数: Value = match serde_json::from_str(&请求文本) {
        Ok(Value::Object(v)) => Value::Object(v),
        _ => return -1,
    };
    let (会话, 历史版本) = {
        let 会话池 = get_session_pool().lock().unwrap();
        match 会话池.get(&session_handle) {
            Some(v) => (v.clone(), v.历史版本),
            None => return -1,
        }
    };
    if 会话.提供商 != "openai" {
        return -2;
    }

    let 最大令牌 = match 请求参数.get("max_tokens") {
        Some(v) => match v.as_i64() {
            Some(n) if n > 0 && n <= i32::MAX as i64 => Some(n),
            _ => return -1,
        },
        None => None,
    };

    let (mut 请求体, 待提交消息) = if 请求参数.get("messages").is_some() {
        let 消息 = match 请求参数.get("messages").and_then(Value::as_array) {
            Some(v) => v.clone(),
            None => return -1,
        };
        let 待提交 = if 消息.len() >= 会话.历史.len() && 消息[..会话.历史.len()] == 会话.历史[..]
        {
            消息[会话.历史.len()..].to_vec()
        } else {
            return -1;
        };
        (请求参数, 待提交)
    } else {
        let 提示 = match 请求参数.get("prompt").and_then(Value::as_str) {
            Some(v) => v.to_string(),
            None => return -1,
        };
        let 带工具 = 请求参数
            .get("tools")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        (
            会话.build_request_body(&提示, true, 带工具),
            vec![json!({"role": "user", "content": 提示})],
        )
    };
    if let Some(最大令牌) = 最大令牌 {
        请求体["max_tokens"] = json!(最大令牌);
    }
    请求体["stream"] = json!(true);
    if 请求体.get("stream_options").is_none() {
        请求体["stream_options"] = json!({"include_usage": true});
    }

    let 流 = ReliableStream::new(session_handle, 历史版本, 待提交消息);
    let 句柄 = alloc_reliable_stream_handle();
    get_reliable_stream_pool()
        .lock()
        .unwrap()
        .insert(句柄, 流.clone());
    thread::spawn(move || run_reliable_stream_worker(流, 会话, 请求体));
    句柄
}

/// 阻塞读取一个规范化事件 JSON。流终止且事件已耗尽时返回空字符串。
#[no_mangle]
pub extern "C" fn qi_llm_stream_v2_next_event(stream_handle: i64) -> *mut c_char {
    let 流 = {
        let 池 = get_reliable_stream_pool().lock().unwrap();
        池.get(&stream_handle).cloned()
    };
    let Some(流) = 流 else {
        return to_c_str_ptr(String::new());
    };
    {
        let _发送守卫 = 流.发送锁.lock().unwrap();
        if 流.元数据.lock().unwrap().终止 && 流.接收器.is_empty() {
            return to_c_str_ptr(String::new());
        }
    }
    match 流.接收器.recv() {
        Ok(事件) => to_c_str_ptr(事件),
        Err(_) => to_c_str_ptr(String::new()),
    }
}

/// 最多阻塞 timeout_ms 毫秒读取一个事件。超时返回非终止 poll.timeout 事件；
/// 流终止且事件已耗尽时仍返回空字符串，以保持 next_event 的终止语义。
#[no_mangle]
pub extern "C" fn qi_llm_stream_v2_next_event_timeout(
    stream_handle: i64,
    timeout_ms: i64,
) -> *mut c_char {
    let 流 = {
        let 池 = get_reliable_stream_pool().lock().unwrap();
        池.get(&stream_handle).cloned()
    };
    let Some(流) = 流 else {
        return to_c_str_ptr(String::new());
    };
    {
        let _发送守卫 = 流.发送锁.lock().unwrap();
        if 流.元数据.lock().unwrap().终止 && 流.接收器.is_empty() {
            return to_c_str_ptr(String::new());
        }
    }
    let 等待毫秒 = timeout_ms.max(0) as u64;
    match 流
        .接收器
        .recv_timeout(std::time::Duration::from_millis(等待毫秒))
    {
        Ok(事件) => to_c_str_ptr(事件),
        Err(crossbeam::channel::RecvTimeoutError::Timeout) => to_c_str_ptr(
            json!({"version": 2, "type": "poll.timeout", "payload": {"timeout_ms": 等待毫秒}})
                .to_string(),
        ),
        Err(crossbeam::channel::RecvTimeoutError::Disconnected) => to_c_str_ptr(String::new()),
    }
}

/// 请求取消并立即排入唯一 cancelled 终止事件，唤醒阻塞的事件读取者。
#[no_mangle]
pub extern "C" fn qi_llm_stream_v2_cancel(stream_handle: i64, reason: *const c_char) -> i64 {
    let 流 = {
        let 池 = get_reliable_stream_pool().lock().unwrap();
        池.get(&stream_handle).cloned()
    };
    let Some(流) = 流 else { return -1 };
    let 原因 = if reason.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(reason) }
            .to_string_lossy()
            .to_string()
    };
    流.已取消.store(true, Ordering::Release);
    流.send_terminal_async("cancelled", json!({"reason": 原因}), "cancelled");
    1
}

#[no_mangle]
pub extern "C" fn qi_llm_stream_v2_snapshot(stream_handle: i64) -> *mut c_char {
    let 流 = {
        let 池 = get_reliable_stream_pool().lock().unwrap();
        池.get(&stream_handle).cloned()
    };
    match 流 {
        Some(v) => to_c_str_ptr(v.snapshot().to_string()),
        None => to_c_str_ptr(json!({"version": 2, "state": "invalid"}).to_string()),
    }
}

/// 完整成功后以 expected_revision 做历史 CAS。成功返回新版本，冲突返回 -2。
#[no_mangle]
pub extern "C" fn qi_llm_stream_v2_commit(stream_handle: i64, expected_revision: i64) -> i64 {
    let 流 = {
        let 池 = get_reliable_stream_pool().lock().unwrap();
        池.get(&stream_handle).cloned()
    };
    let Some(流) = 流 else { return -1 };
    let mut 元数据 = 流.元数据.lock().unwrap();
    if !元数据.终止
        || 元数据.状态 != "completed"
        || 元数据.决议 == ReliableStreamResolution::已放弃
    {
        return -3;
    }
    if 元数据.决议 == ReliableStreamResolution::已提交 {
        return -4;
    }
    let 助手消息 = ReliableStream::assemble_assistant_msg_from_meta(&元数据);
    let mut 会话池 = get_session_pool().lock().unwrap();
    let Some(会话) = 会话池.get_mut(&流.会话句柄) else {
        return -1;
    };
    if 会话.历史版本 != expected_revision || expected_revision != 流.打开时历史版本 {
        return -2;
    }
    会话.历史.extend(流.待提交消息.clone());
    会话.历史.push(助手消息);
    if let Some(用量) = 元数据.用量 {
        会话.最近用量 = 用量;
        会话.record_budget_usage();
    }
    会话.历史版本 += 1;
    let 新版本 = 会话.历史版本;
    元数据.决议 = ReliableStreamResolution::已提交;
    新版本
}

/// 放弃流结果，不修改历史。
#[no_mangle]
pub extern "C" fn qi_llm_stream_v2_abort(stream_handle: i64) -> i64 {
    let 流 = {
        let 池 = get_reliable_stream_pool().lock().unwrap();
        池.get(&stream_handle).cloned()
    };
    let Some(流) = 流 else { return -1 };
    let mut 元数据 = 流.元数据.lock().unwrap();
    if 元数据.决议 == ReliableStreamResolution::已提交 {
        return -2;
    }
    元数据.决议 = ReliableStreamResolution::已放弃;
    1
}

/// 仅释放句柄；不提交历史。仍在运行的流会先取消。
#[no_mangle]
pub extern "C" fn qi_llm_stream_v2_close(stream_handle: i64) -> i64 {
    let 流 = get_reliable_stream_pool()
        .lock()
        .unwrap()
        .remove(&stream_handle);
    let Some(流) = 流 else { return -1 };
    let 终止 = 流.元数据.lock().unwrap().终止;
    if !终止 {
        流.已取消.store(true, Ordering::Release);
    }
    1
}

#[no_mangle]
pub extern "C" fn qi_llm_history_revision(session_handle: i64) -> i64 {
    get_session_pool()
        .lock()
        .unwrap()
        .get(&session_handle)
        .map(|v| v.历史版本)
        .unwrap_or(-1)
}

#[no_mangle]
pub extern "C" fn qi_llm_runtime_capability(capability: *const c_char) -> i64 {
    if capability.is_null() {
        return 0;
    }
    let 名称 = unsafe { CStr::from_ptr(capability) }.to_string_lossy();
    match 名称.as_ref() {
        "stream_v2"
        | "stream_v2_openai_sse"
        | "stream_v2_cancel"
        | "stream_v2_timed_poll"
        | "history_revision_cas" => 1,
        _ => 0,
    }
}

/// 打开流式 LLM 对话。走磁带闸（见 打开流带磁带）：回放/缓存命中不打 HTTP。
///
/// 返回: 流句柄 (>0 成功, <0 失败；失败原因打到 stderr)
#[no_mangle]
pub extern "C" fn qi_llm_stream_chat(session_handle: i64, prompt: *const c_char) -> i64 {
    if prompt.is_null() {
        return -1;
    }

    unsafe {
        let 提示 = CStr::from_ptr(prompt).to_string_lossy().to_string();

        let 会话克隆 = {
            let 会话池 = get_session_pool().lock().unwrap();
            match 会话池.get(&session_handle) {
                Some(会话) => 会话.clone(),
                None => return -1,
            }
        };

        let 请求体 = 会话克隆.build_request_body(&提示, true, false);
        let 流 = match open_stream_with_tape(&会话克隆, session_handle, 提示, 请求体, false, false)
        {
            Ok(流) => 流,
            Err(错误) => {
                eprintln!("流式对话失败: {}", 错误);
                return -1;
            }
        };

        let mut 计数器 = get_stream_counter().lock().unwrap();
        *计数器 += 1;
        let 流句柄 = *计数器;

        let mut 流池 = get_stream_pool().lock().unwrap();
        流池.insert(流句柄, 流);

        流句柄
    }
}

/// 流式 + 工具：开一个带 tools 的流式对话。内容片段照常通过 读取流 流出，
/// tool_calls 在 runtime 侧按 index 累积，结束后用 流取助手消息 取完整 assistant 消息。
#[no_mangle]
pub extern "C" fn qi_llm_stream_chat_with_tools(session_handle: i64, prompt: *const c_char) -> i64 {
    if prompt.is_null() {
        return -1;
    }
    unsafe {
        let 提示 = CStr::from_ptr(prompt).to_string_lossy().to_string();
        let 会话克隆 = {
            let 会话池 = get_session_pool().lock().unwrap();
            match 会话池.get(&session_handle) {
                Some(会话) => 会话.clone(),
                None => return -1,
            }
        };
        let 请求体 = 会话克隆.build_request_body(&提示, true, true);
        let 流 = match open_stream_with_tape(&会话克隆, session_handle, 提示, 请求体, true, false)
        {
            Ok(流) => 流,
            Err(错误) => {
                eprintln!("流式工具对话失败: {}", 错误);
                return -1;
            }
        };
        let 流句柄 = {
            let mut 计数器 = get_stream_counter().lock().unwrap();
            *计数器 += 1;
            *计数器
        };
        let mut 流池 = get_stream_pool().lock().unwrap();
        流池.insert(流句柄, 流);
        流句柄
    }
}

/// 工具结果回写后，流式继续推理。返回新的流句柄。
#[no_mangle]
pub extern "C" fn qi_llm_stream_continue_with_tools(session_handle: i64) -> i64 {
    let 会话克隆 = {
        let 会话池 = get_session_pool().lock().unwrap();
        match 会话池.get(&session_handle) {
            Some(会话) => 会话.clone(),
            None => return -1,
        }
    };
    let mut 请求体 = 会话克隆.build_continue_request_body(true);
    请求体["stream"] = json!(true);
    let 流 =
        match open_stream_with_tape(&会话克隆, session_handle, String::new(), 请求体, true, true)
        {
            Ok(流) => 流,
            Err(错误) => {
                eprintln!("流式续传失败: {}", 错误);
                return -1;
            }
        };
    let 流句柄 = {
        let mut 计数器 = get_stream_counter().lock().unwrap();
        *计数器 += 1;
        *计数器
    };
    let mut 流池 = get_stream_pool().lock().unwrap();
    流池.insert(流句柄, 流);
    流句柄
}

/// 取本轮流式对话拼好的 assistant 消息 JSON（含 content + tool_calls）。
/// 须在该流读到底（读取流 返回空）后调用；可直接喂给 has_tool_call / get_tool_call_* 派发。
#[no_mangle]
pub extern "C" fn qi_llm_stream_assistant_message(stream_handle: i64) -> *mut c_char {
    let 流池 = get_stream_pool().lock().unwrap();
    if let Some(流) = 流池.get(&stream_handle) {
        return to_c_str_ptr(流.assemble_assistant_msg().to_string());
    }
    to_c_str_ptr(String::new())
}

/// 读取流式对话的下一个片段。结束时返回空字符串。
#[no_mangle]
pub extern "C" fn qi_llm_stream_next(stream_handle: i64) -> *mut c_char {
    let mut 流池 = get_stream_pool().lock().unwrap();

    if let Some(流) = 流池.get_mut(&stream_handle) {
        match 流.read_next_chunk() {
            Ok(Some(片段)) => return to_c_str_ptr(片段),
            Ok(None) => return to_c_str_ptr(String::new()),
            Err(错误) => return to_c_str_ptr(format!("流式读取失败: {}", 错误)),
        }
    }

    to_c_str_ptr("".to_string())
}

/// 关闭流式对话，并把已经收到的内容写入会话历史。
/// 录制模式（QI_LLM_RECORD/CACHE 真调路径）在此把整条流落盘到磁带。
#[no_mangle]
pub extern "C" fn qi_llm_stream_close(stream_handle: i64) -> i64 {
    let 流 = {
        let mut 流池 = get_stream_pool().lock().unwrap();
        流池.remove(&stream_handle)
    };

    if let Some(流) = 流 {
        flush_stream_tape(&流);
        save_stream_history(&流);
        return 1;
    }

    -1
}

/// 注册工具定义。
///
/// parameters_json 应是 JSON Schema 对象字符串，例如 {"type":"object","properties":{...}}
#[no_mangle]
pub extern "C" fn qi_llm_register_tool(
    session_handle: i64,
    tool_name: *const c_char,
    tool_description: *const c_char,
    parameters_json: *const c_char,
) -> i64 {
    if tool_name.is_null() || tool_description.is_null() || parameters_json.is_null() {
        return -1;
    }

    let mut 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get_mut(&session_handle) {
        unsafe {
            let 工具名 = CStr::from_ptr(tool_name).to_string_lossy().to_string();
            let 工具描述 = CStr::from_ptr(tool_description)
                .to_string_lossy()
                .to_string();
            let 参数文本 = CStr::from_ptr(parameters_json)
                .to_string_lossy()
                .to_string();
            let 安全工具名 = sanitize_tool_name(&工具名);
            let 参数结构 = serde_json::from_str::<Value>(&参数文本)
                .unwrap_or_else(|_| json!({"type": "object", "properties": {}}));

            会话.工具列表.push(json!({
                "type": "function",
                "function": {
                    "name": 安全工具名,
                    "description": format!("{}（Qi工具名：{}）", 工具描述, 工具名),
                    "parameters": 参数结构
                }
            }));
            会话.工具名称映射.insert(安全工具名, 工具名);
            return 1;
        }
    }

    -1
}

/// 清空会话工具定义。
#[no_mangle]
pub extern "C" fn qi_llm_clear_tools(session_handle: i64) -> i64 {
    let mut 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get_mut(&session_handle) {
        会话.工具列表.clear();
        会话.工具名称映射.clear();
        return 1;
    }
    -1
}

/// 带工具调用能力的对话，返回 assistant message JSON。
#[no_mangle]
pub extern "C" fn qi_llm_chat_with_tools(
    session_handle: i64,
    prompt: *const c_char,
) -> *mut c_char {
    if prompt.is_null() {
        return to_c_str_ptr("LLM调用失败: 提示为空".to_string());
    }

    let mut 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get_mut(&session_handle) {
        unsafe {
            let 提示 = CStr::from_ptr(prompt).to_string_lossy().to_string();
            match 会话.call_tools_api(&提示) {
                Ok(消息) => {
                    会话.历史.push(json!({
                        "role": "user",
                        "content": 提示
                    }));
                    会话.历史.push(消息.clone());
                    会话.历史版本 += 1;
                    return to_c_str_ptr(消息.to_string());
                }
                Err(错误) => return to_c_str_ptr(format!("工具对话失败: {}", 错误)),
            }
        }
    }

    to_c_str_ptr("LLM调用失败: 无效会话句柄".to_string())
}

/// 添加工具结果后继续模型推理，返回 assistant message JSON。
#[no_mangle]
pub extern "C" fn qi_llm_continue_with_tools(session_handle: i64) -> *mut c_char {
    let mut 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get_mut(&session_handle) {
        match 会话.continue_tools_api() {
            Ok(消息) => {
                会话.历史.push(消息.clone());
                会话.历史版本 += 1;
                return to_c_str_ptr(消息.to_string());
            }
            Err(错误) => return to_c_str_ptr(format!("继续工具对话失败: {}", 错误)),
        }
    }

    to_c_str_ptr("LLM调用失败: 无效会话句柄".to_string())
}

fn parse_tool_calls(assistant_message_json: *const c_char) -> Option<Value> {
    parse_tool_call_at(assistant_message_json, 0)
}

/// 按 index 取 tool_calls[index]。支持 parallel tool_calls：模型一次返
/// N 个工具调用时，harness 循环 0..N 各取一个 dispatch。
fn parse_tool_call_at(assistant_message_json: *const c_char, index: usize) -> Option<Value> {
    if assistant_message_json.is_null() {
        return None;
    }
    unsafe {
        let 文本 = CStr::from_ptr(assistant_message_json)
            .to_string_lossy()
            .to_string();
        let 消息: Value = serde_json::from_str(&文本).ok()?;
        消息
            .get("tool_calls")
            .and_then(|calls| calls.get(index))
            .cloned()
    }
}

/// 取 tool_calls 数组长度。模型一次返多个 parallel tool_calls 时用。
#[no_mangle]
pub extern "C" fn qi_llm_get_tool_call_count(assistant_message_json: *const c_char) -> i64 {
    if assistant_message_json.is_null() {
        return 0;
    }
    unsafe {
        let 文本 = CStr::from_ptr(assistant_message_json)
            .to_string_lossy()
            .to_string();
        let 消息: Value = match serde_json::from_str(&文本) {
            Ok(v) => v,
            Err(_) => return 0,
        };
        消息
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .map(|a| a.len() as i64)
            .unwrap_or(0)
    }
}

/// 按 index 取第 i 个工具调用的 ID
#[no_mangle]
pub extern "C" fn qi_llm_get_tool_call_id_at(
    assistant_message_json: *const c_char,
    index: i64,
) -> *mut c_char {
    let 调用 = match parse_tool_call_at(assistant_message_json, index as usize) {
        Some(c) => c,
        None => return std::ptr::null_mut(),
    };
    let id = 调用
        .get("id")
        .and_then(|i| i.as_str())
        .unwrap_or("")
        .to_string();
    to_c_str_ptr(id)
}

/// 按 index 取第 i 个工具调用的名称（中文化）
#[no_mangle]
pub extern "C" fn qi_llm_get_tool_call_name_at(
    session_handle: i64,
    assistant_message_json: *const c_char,
    index: i64,
) -> *mut c_char {
    let 调用 = match parse_tool_call_at(assistant_message_json, index as usize) {
        Some(c) => c,
        None => return std::ptr::null_mut(),
    };
    let 安全名称 = 调用
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string();
    let 会话池 = get_session_pool().lock().unwrap();
    let 名称 = 会话池
        .get(&session_handle)
        .and_then(|s| s.工具名称映射.get(&安全名称))
        .cloned()
        .unwrap_or(安全名称);
    to_c_str_ptr(名称)
}

/// 按 index 取第 i 个工具调用的参数 JSON
#[no_mangle]
pub extern "C" fn qi_llm_get_tool_call_arguments_at(
    assistant_message_json: *const c_char,
    index: i64,
) -> *mut c_char {
    let 调用 = match parse_tool_call_at(assistant_message_json, index as usize) {
        Some(c) => c,
        None => return std::ptr::null_mut(),
    };
    let 参数 = 调用.get("function").and_then(|f| f.get("arguments"));
    let 文本 = match 参数 {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    };
    to_c_str_ptr(文本)
}

/// 判断 assistant message JSON 是否包含工具调用。
#[no_mangle]
pub extern "C" fn qi_llm_has_tool_call(assistant_message_json: *const c_char) -> i64 {
    if parse_tool_calls(assistant_message_json).is_some() {
        1
    } else {
        0
    }
}

/// 获取第一个工具调用 ID。
#[no_mangle]
pub extern "C" fn qi_llm_get_tool_call_id(assistant_message_json: *const c_char) -> *mut c_char {
    let 调用 = match parse_tool_calls(assistant_message_json) {
        Some(调用) => 调用,
        None => return std::ptr::null_mut(),
    };

    let 调用ID = 调用
        .get("id")
        .and_then(|id| id.as_str())
        .unwrap_or("")
        .to_string();

    to_c_str_ptr(调用ID)
}

/// 获取第一个工具调用名称；返回 Qi 原始中文工具名。
#[no_mangle]
pub extern "C" fn qi_llm_get_tool_call_name(
    session_handle: i64,
    assistant_message_json: *const c_char,
) -> *mut c_char {
    let 调用 = match parse_tool_calls(assistant_message_json) {
        Some(调用) => 调用,
        None => return std::ptr::null_mut(),
    };

    let 安全名称 = 调用
        .get("function")
        .and_then(|func| func.get("name"))
        .and_then(|name| name.as_str())
        .unwrap_or("")
        .to_string();

    let 会话池 = get_session_pool().lock().unwrap();
    let 名称 = 会话池
        .get(&session_handle)
        .and_then(|会话| 会话.工具名称映射.get(&安全名称))
        .cloned()
        .unwrap_or(安全名称);

    to_c_str_ptr(名称)
}

/// 获取第一个工具调用参数 JSON。
#[no_mangle]
pub extern "C" fn qi_llm_get_tool_call_arguments(
    assistant_message_json: *const c_char,
) -> *mut c_char {
    let 调用 = match parse_tool_calls(assistant_message_json) {
        Some(调用) => 调用,
        None => return std::ptr::null_mut(),
    };

    let 参数 = 调用.get("function").and_then(|func| func.get("arguments"));

    let 参数文本 = match 参数 {
        Some(Value::String(s)) => s.clone(),
        Some(value) => value.to_string(),
        None => String::new(),
    };

    to_c_str_ptr(参数文本)
}

/// 添加工具执行结果到会话历史，供下一次工具对话继续推理。
#[no_mangle]
pub extern "C" fn qi_llm_add_tool_result(
    session_handle: i64,
    tool_call_id: *const c_char,
    tool_name: *const c_char,
    result: *const c_char,
) -> i64 {
    if tool_call_id.is_null() || result.is_null() {
        return -1;
    }

    let mut 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get_mut(&session_handle) {
        unsafe {
            let 调用ID = CStr::from_ptr(tool_call_id).to_string_lossy().to_string();
            let 结果 = CStr::from_ptr(result).to_string_lossy().to_string();
            let 工具名 = if tool_name.is_null() {
                String::new()
            } else {
                CStr::from_ptr(tool_name).to_string_lossy().to_string()
            };
            let 安全工具名 = sanitize_tool_name(&工具名);

            let mut 工具消息 = json!({
                "role": "tool",
                "tool_call_id": 调用ID,
                "content": 结果
            });

            if !安全工具名.is_empty() {
                工具消息["name"] = json!(安全工具名);
            }

            会话.历史.push(工具消息);
            会话.历史版本 += 1;
            return 1;
        }
    }

    -1
}

/// 设置会话配置参数
///
/// 参数:
/// - session_handle: 会话句柄
/// - key: 配置键 (如 "temperature", "max_tokens")
/// - value: 配置值
///
/// 返回: 1 成功, -1 失败
#[no_mangle]
pub extern "C" fn qi_llm_set_config(
    session_handle: i64,
    key: *const c_char,
    value: *const c_char,
) -> i64 {
    if key.is_null() || value.is_null() {
        return -1;
    }

    let mut 会话池 = get_session_pool().lock().unwrap();

    if let Some(会话) = 会话池.get_mut(&session_handle) {
        unsafe {
            let 键 = CStr::from_ptr(key).to_string_lossy().to_string();
            let 值 = CStr::from_ptr(value).to_string_lossy().to_string();
            // provider 走配置口切换："openai"（默认）/"anthropic"/"gemini"
            if 键 == "provider" {
                会话.提供商 = 值.trim().to_ascii_lowercase();
            }
            会话.配置.insert(键, 值);
            return 1;
        }
    }

    -1
}

/// 清空对话历史
///
/// 参数:
/// - session_handle: 会话句柄
///
/// 返回: 1 成功, -1 失败
#[no_mangle]
pub extern "C" fn qi_llm_clear_history(session_handle: i64) -> i64 {
    let mut 会话池 = get_session_pool().lock().unwrap();

    if let Some(会话) = 会话池.get_mut(&session_handle) {
        会话.历史.clear();
        会话.历史版本 += 1;
        return 1;
    }

    -1
}

/// 获取对话历史记录数
///
/// 参数:
/// - session_handle: 会话句柄
///
/// 返回: 历史记录数 (>=0 成功, <0 失败)
#[no_mangle]
pub extern "C" fn qi_llm_get_history_count(session_handle: i64) -> i64 {
    let 会话池 = get_session_pool().lock().unwrap();

    if let Some(会话) = 会话池.get(&session_handle) {
        return 会话.历史.len() as i64;
    }

    -1
}

/// 获取整段对话历史（OpenAI 消息数组的 JSON 字符串）。
///
/// 历史里每条是 {"role":..,"content":..[, "tool_calls"/"tool_call_id"..]}。
/// 上下文窗口管理（qi-harness 上下文 模块）靠它把历史读到 Qi 侧，数 token、
/// 决定丢哪些/摘要哪些，再用 qi_llm_set_history_json 写回。
///
/// 会话不存在返回空数组 "[]"。返回串需 qi_llm_free_string 释放。
#[no_mangle]
pub extern "C" fn qi_llm_get_history_json(session_handle: i64) -> *mut c_char {
    let 会话池 = get_session_pool().lock().unwrap();
    let 文本 = if let Some(会话) = 会话池.get(&session_handle) {
        Value::Array(会话.历史.clone()).to_string()
    } else {
        "[]".to_string()
    };
    crate::stdlib::qi_str::rc_cstr_from_string(文本)
}

/// 用一个 JSON 数组字符串**整体替换**对话历史。
///
/// 入参必须是消息对象数组（[{"role":..,"content":..}, ...]）。解析失败或不是
/// 数组则不改动、返回 -1。成功返回替换后历史条数（>=0）。这是上下文压缩的写回口：
/// Qi 侧构造「1 条摘要 system 消息 + 最近 M 条」的新数组塞回来即可。
#[no_mangle]
pub extern "C" fn qi_llm_set_history_json(session_handle: i64, history_json: *const c_char) -> i64 {
    if history_json.is_null() {
        return -1;
    }
    let 文本 = unsafe { CStr::from_ptr(history_json) }
        .to_string_lossy()
        .to_string();
    let 解析: Value = match serde_json::from_str(&文本) {
        Ok(v) => v,
        Err(_) => return -1,
    };
    let 新历史 = match 解析 {
        Value::Array(a) => a,
        _ => return -1,
    };
    let mut 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get_mut(&session_handle) {
        let 条数 = 新历史.len() as i64;
        会话.历史 = 新历史;
        会话.历史版本 += 1;
        条数
    } else {
        -1
    }
}

/// 设置会话 token 预算上限（0 = 取消限制）。设置后每次非流式调用自动累计 usage.total，
/// 累计达到上限 → 后续调用**直接拒绝**（返回 "LLM调用失败: 预算超限..."，不打 API）。
/// 返回 1 成功 / -1 会话不存在。
#[no_mangle]
pub extern "C" fn qi_llm_set_budget(session_handle: i64, limit: i64) -> i64 {
    let mut 会话池 = get_session_pool().lock().unwrap();
    if let Some(会话) = 会话池.get_mut(&session_handle) {
        会话.预算上限 = limit.max(0);
        return 1;
    }
    -1
}

/// 会话累计已用 token（预算记账值）。会话不存在 → 0。
#[no_mangle]
pub extern "C" fn qi_llm_budget_used(session_handle: i64) -> i64 {
    let 会话池 = get_session_pool().lock().unwrap();
    会话池.get(&session_handle).map(|s| s.累计用量).unwrap_or(0)
}

/// 最近一次非流式请求的 token 用量，返回 JSON 串 {"prompt":..,"completion":..,"total":..}。
/// 会话不存在或尚无请求 → 全 0。用于成本/预算统计（span 里记真实 tokens）。
#[no_mangle]
pub extern "C" fn qi_llm_last_usage(session_handle: i64) -> *mut c_char {
    let 会话池 = get_session_pool().lock().unwrap();
    let (p, c, t) = 会话池
        .get(&session_handle)
        .map(|s| s.最近用量)
        .unwrap_or((0, 0, 0));
    let 文本 = json!({"prompt": p, "completion": c, "total": t}).to_string();
    crate::stdlib::qi_str::rc_cstr_from_string(文本)
}

/// 关闭LLM会话
///
/// 参数:
/// - session_handle: 会话句柄
///
/// 返回: 1 成功, -1 失败
#[no_mangle]
pub extern "C" fn qi_llm_close_session(session_handle: i64) -> i64 {
    let mut 会话池 = get_session_pool().lock().unwrap();

    if 会话池.remove(&session_handle).is_some() {
        return 1;
    }

    -1
}

/// 释放LLM返回的字符串
///
/// 参数:
/// - s: 字符串指针
#[no_mangle]
pub extern "C" fn qi_llm_free_string(s: *mut c_char) {
    // 委托 rc_cstr_release：非 RC 指针一次性警告后静默泄漏，不崩溃
    crate::stdlib::qi_str::rc_cstr_release(s);
}

// ============================================================================
// 异步 LLM API
// ============================================================================

use crate::async_runtime::future::Future;
use std::thread;

/// 异步发送消息到LLM (返回 未来<字符串>)
///
/// 参数:
/// - session_handle: 会话句柄
/// - prompt: 用户提示
///
/// 返回: Future 指针 (需要使用 等待 关键字获取结果)
#[no_mangle]
pub extern "C" fn qi_llm_chat_async(session_handle: i64, prompt: *const c_char) -> *mut Future {
    if prompt.is_null() {
        return std::ptr::null_mut();
    }

    unsafe {
        let 提示 = CStr::from_ptr(prompt).to_string_lossy().to_string();

        // 获取会话的克隆
        let mut 会话克隆 = {
            let 会话池 = get_session_pool().lock().unwrap();
            match 会话池.get(&session_handle) {
                Some(会话) => 会话.clone(),
                None => return std::ptr::null_mut(),
            }
        };

        // 创建一个 pending Future。
        // 完成/失败必须走 complete()/fail() —— 它们会 fire notify + sm_wakers。
        // （旧实现手工翻 state/value Arc，notify 在 spawn 之后另建、没传进线程：
        //   HTTP 完成时无人被唤醒，等待 只要在完成前开始就永远 park —— lost wakeup。
        //   并行扇出「先发后等」必踩。）
        let future = Box::new(Future::pending());
        let 完成端 = Future {
            state: future.state.clone(),
            value: future.value.clone(),
            error: future.error.clone(),
            notify: future.notify.clone(),
            sm_wakers: future.sm_wakers.clone(),
        };

        // 在后台线程中执行 HTTP 请求
        thread::spawn(move || {
            match 会话克隆.call_api(&提示) {
                Ok(响应) => {
                    // 更新会话历史
                    {
                        let mut 会话池 = get_session_pool().lock().unwrap();
                        if let Some(会话) = 会话池.get_mut(&session_handle) {
                            会话.历史.push(json!({
                                "role": "user",
                                "content": 提示.clone()
                            }));
                            会话.历史.push(json!({
                                "role": "assistant",
                                "content": 响应.clone()
                            }));
                            会话.历史版本 += 1;
                        }
                    }

                    完成端.complete(crate::async_runtime::future::FutureValue::String(响应));
                }
                Err(错误) => {
                    完成端.fail(format!("LLM异步调用失败: {}", 错误));
                }
            }
        });

        Box::into_raw(future)
    }
}

// ───────── 给 qi 侧实现用的三件套（会话视图 / 交换 / 落账） ─────────
//
// 标准库.大模型 的 对话 与 嵌入 已经改成 qi 写（qi/标准库/大模型.qi）。
// 缝划在这里，理由是三条约束互相咬死：
//
// 1. **密钥不能进 qi**。所以 qi 拿不到能自己发请求的东西，HTTP 必须留在这边。
// 2. **会话池只能有一个**。流式和工具调用还在 Rust，跟 对话 共用同一份历史；
//    要是 qi 另起一套会话，用户 对话 完再 流式对话 就接不上上文了。
// 3. **磁带键必须一模一样**。键是 DefaultHasher 打在 serde_json 序列化文本上
//    （见 磁带::请求键），而 serde_json 开了 preserve_order —— 键序即插入序，
//    换个顺序就是另一个键。AIOne 课程那批录制磁带全靠这个键命中，
//    错一个字段顺序就是**静默全部回放未命中**。所以键只能在 Rust 这边算。
//
// 于是分工：qi 负责**请求成形 + 响应归一化**（各家 provider 的形状差异，
// 也正是改得最勤的那部分），Rust 负责状态、密钥、HTTP、磁带、预算闸。
//
// qi 侧一次 对话 的时序：
//   会话视图 → (qi 拼请求体) → 交换 → (qi 归一化取文本和用量) → 落账

/// 会话的只读视图，JSON。**不含密钥** —— 密钥从不离开 Rust。
///
/// 句柄无效返回 `{}`（不是错误串：调用方本来就要 JSON 解析，
/// 给个空对象让它按「字段都取不到」走，比多一条字符串分支干净）。
#[no_mangle]
pub extern "C" fn qi_llm_session_view(session_handle: i64) -> *mut c_char {
    let pool = get_session_pool().lock().unwrap();
    let Some(session) = pool.get(&session_handle) else {
        return crate::stdlib::qi_str::rc_cstr_from_string("{}".to_string());
    };
    let cfg: serde_json::Map<String, Value> = session
        .配置
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let name_map: serde_json::Map<String, Value> = session
        .工具名称映射
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let view = json!({
        "端点": session.端点,
        "模型": session.模型,
        "提供商": session.提供商,
        "配置": Value::Object(cfg),
        "历史": session.历史,
        "预算上限": session.预算上限,
        "累计用量": session.累计用量,
        // 提示缓存计数（累计）。跟 累计用量 并列而不是并进去 —— 见 qi_llm_record_cache。
        "累计缓存读": session.cache_read_total,
        "累计缓存写": session.cache_write_total,
        "有密钥": session.密钥.is_some(),
        // 工具定义已经是**注册时就成形好**的 OpenAI 形状（含 provider-safe 名），
        // qi 侧按 provider 再翻译。名称映射是 安全名 → Qi 原名，取工具调用名字要用。
        "工具列表": session.工具列表,
        "工具名称映射": Value::Object(name_map),
    });
    crate::stdlib::qi_str::rc_cstr_from_string(view.to_string())
}

/// 把 qi 拼好的请求体发出去，返回响应体。中间夹预算闸和磁带闸。
///
/// `用途`：
/// - `"chat"`  → 走 请求端点()，**过预算闸**（超限直接拒，不打 API）
/// - `"embed"` → 走 嵌入端点()，**不过预算闸也不记账**（跟原 嵌入 的语义一致：
///               只读会话。改这条会让嵌入悄悄吃掉对话预算）
///
/// 返回 JSON：成功 `{"ok":true,"body":<响应体>}`，失败 `{"ok":false,"error":"..."}`。
/// 不用「返回错误串」那种约定 —— 响应体本身就是 JSON，两者混在一个通道里
/// 迟早会有个响应体恰好长得像错误串。
#[no_mangle]
pub extern "C" fn qi_llm_exchange(
    session_handle: i64,
    purpose: *const c_char,
    request_json: *const c_char,
) -> *mut c_char {
    fn fail(msg: String) -> *mut c_char {
        crate::stdlib::qi_str::rc_cstr_from_string(json!({"ok": false, "error": msg}).to_string())
    }
    if purpose.is_null() || request_json.is_null() {
        return fail("参数为空".to_string());
    }
    let purpose = unsafe { CStr::from_ptr(purpose) }
        .to_string_lossy()
        .to_string();
    let req_text = unsafe { CStr::from_ptr(request_json) }
        .to_string_lossy()
        .to_string();
    let req_body: Value = match serde_json::from_str(&req_text) {
        Ok(v) => v,
        Err(e) => return fail(format!("请求体不是合法 JSON: {}", e)),
    };

    let pool = get_session_pool().lock().unwrap();
    let Some(session) = pool.get(&session_handle) else {
        return fail("无效会话句柄".to_string());
    };

    let outcome = match purpose.as_str() {
        // 嵌入不过预算闸也不合 extra_body —— 跟原 嵌入 的语义逐条一致
        // （请求体就是 {"model","input"}，只读会话）。
        "embed" => session.embed_request_response(req_body),
        "chat" => match session.check_budget() {
            Err(e) => Err(e),
            // extra_body 不在这里合 —— 合并**位置**会影响键序，而位置只有 qi
            // 那边知道：单轮对话是「合完就发」，多候选却是「合完再加 n」。
            // 在这儿统一合的话，多候选就变成「加 n 再合」，extra_body 带一个
            // 新键时键序就跟原实现不同了。qi 侧调 合并额外参数 自己挑时机。
            Ok(()) => session.request_response(req_body),
        },
        other => Err(format!("未知用途「{}」（只认 chat / embed）", other)),
    };

    match outcome {
        Ok(body) => crate::stdlib::qi_str::rc_cstr_from_string(
            json!({"ok": true, "body": body}).to_string(),
        ),
        Err(e) => fail(e),
    }
}

// ───────── 流式：给 qi 侧实现用 ─────────
//
// 简单流（流式对话 / 读取流 / 关闭流）已改成 qi 写。分工跟非流式一样：
// Rust 负责带鉴权把请求发出去、以及流式磁带的存取；SSE 分帧、增量拼接、
// 历史落账都在 qi（标准库.大模型 + 标准库.事件流）。
//
// 流式磁带存的不是原始响应，是**解析后的内容块列表** —— 所以录制方必须是
// 产生块的那一侧，也就是 qi。这两个函数就是那道存取口。

/// 带鉴权发出流式请求，把响应接进 HTTP 流池，返回**HTTP 流句柄**。
///
/// 鉴权与端点按 provider 走（跟非流式 发送请求体 同一套：anthropic 用
/// x-api-key + anthropic-version，gemini 用 x-goog-api-key，其余 Bearer）。
/// 密钥不出 Rust。
///
/// 返回正数句柄；-1 参数无效 / -2 无效会话 / -3 请求失败或非 2xx。
#[no_mangle]
pub extern "C" fn qi_llm_stream_open(session_handle: i64, request_json: *const c_char) -> i64 {
    if request_json.is_null() {
        return -1;
    }
    let req_text = unsafe { CStr::from_ptr(request_json) }
        .to_string_lossy()
        .to_string();
    let Ok(req_body) = serde_json::from_str::<Value>(&req_text) else {
        return -1;
    };
    let session = {
        let pool = get_session_pool().lock().unwrap();
        match pool.get(&session_handle) {
            Some(s) => s.clone(),
            None => return -2,
        }
    };
    match session.send_request_body(req_body) {
        Ok(resp) => crate::io::http_stream_ffi::register_response(resp),
        Err(e) => {
            eprintln!("[qi-llm] 流式请求失败: {}", e);
            -3
        }
    }
}

/// 查流式磁带。返回 JSON：命中 `{"命中":1,"块":["…"]}`，未命中 `{"命中":0}`。
///
/// 还回一个 `"回放":1/0` 告诉 qi 当前是不是 REPLAY 档 —— 未命中且在 REPLAY 档
/// 下必须**报错而不是去联网**，否则「离线回放」这个承诺就破了（课堂上服务端
/// 注入的是假 URL/KEY，真联网只会得到一个看不懂的网络错误）。
#[no_mangle]
pub extern "C" fn qi_llm_stream_tape_get(request_json: *const c_char) -> *mut c_char {
    let replaying = env_flag_enabled(&["QI_LLM_REPLAY"]);
    let caching = env_flag_enabled(&["QI_LLM_CACHE"]);
    let recording = env_flag_enabled(&["QI_LLM_RECORD"]);
    let mut out = json!({
        "命中": 0,
        "回放": if replaying { 1 } else { 0 },
        "要录": if recording || caching { 1 } else { 0 },
    });
    if request_json.is_null() {
        return crate::stdlib::qi_str::rc_cstr_from_string(out.to_string());
    }
    let req_text = unsafe { CStr::from_ptr(request_json) }
        .to_string_lossy()
        .to_string();
    let Ok(req_body) = serde_json::from_str::<Value>(&req_text) else {
        return crate::stdlib::qi_str::rc_cstr_from_string(out.to_string());
    };
    let key = stream_tape_key(&req_body);
    out["键"] = json!(key);
    if replaying || caching {
        if let Some(val) = 磁带::get_compat(&req_body, "stream:") {
            let (chunks, _tools) = parse_stream_tape_val(&val);
            out["命中"] = json!(1);
            out["块"] = json!(chunks);
            // 工具流的磁带值是 {"chunks":[…],"tool_calls":[…]}；tool_calls 原样
            // 透给 qi（它就是 OpenAI 形状的调用对象），qi 侧拿去还原 assistant 消息。
            if let Some(calls) = val.get("tool_calls") {
                out["工具调用"] = calls.clone();
            }
        }
    }
    crate::stdlib::qi_str::rc_cstr_from_string(out.to_string())
}

/// 把一条读尽的纯文本流落盘。`chunks_json` 是内容块字符串数组。
///
/// **只在流读尽时调**（qi 侧判定）—— 半途关流不录，否则磁带里存下的是个
/// 截断的回答，之后每次回放都拿到半句话，而且完全看不出来是磁带的问题。
///
/// `tool_calls_json` 传空串表示纯文本流（磁带值就是块数组）；带工具的流传
/// tool_calls 数组，磁带值变成 `{"chunks":[…],"tool_calls":[…]}` —— 回放时
/// 要靠它还原完整 assistant 消息，否则续传对不上是哪个调用。
#[no_mangle]
pub extern "C" fn qi_llm_stream_tape_put(
    request_json: *const c_char,
    chunks_json: *const c_char,
    tool_calls_json: *const c_char,
) -> i64 {
    if request_json.is_null() || chunks_json.is_null() {
        return 0;
    }
    let req_text = unsafe { CStr::from_ptr(request_json) }
        .to_string_lossy()
        .to_string();
    let chunks_text = unsafe { CStr::from_ptr(chunks_json) }
        .to_string_lossy()
        .to_string();
    let (Ok(req_body), Ok(chunks)) = (
        serde_json::from_str::<Value>(&req_text),
        serde_json::from_str::<Value>(&chunks_text),
    ) else {
        return 0;
    };
    let tools_text = if tool_calls_json.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(tool_calls_json) }
            .to_string_lossy()
            .to_string()
    };
    // 形状由「是不是工具流」决定，**不是**「有没有工具调用」：带工具但模型这轮
    // 没调工具时，仍然存 `{"chunks":[…]}` 对象（只是没有 tool_calls 键）。
    // 按「有没有调用」分的话，同一条流在两种实现下会存成不同形状，
    // 磁带互放就对不上。qi 侧传空串表示纯文本流。
    let val = match serde_json::from_str::<Value>(&tools_text) {
        Ok(Value::Array(calls)) if !calls.is_empty() => {
            json!({ "chunks": chunks, "tool_calls": Value::Array(calls) })
        }
        Ok(Value::Array(_)) => json!({ "chunks": chunks }),
        _ => chunks,
    };
    磁带::put(&stream_tape_key(&req_body), &val);
    1
}

/// 把会话配置里的 extra_body 合进请求体，返回合并后的请求体 JSON。
///
/// 合并规则本身留在 Rust：里面有一条「两边都是数组时**追加**而不是覆盖」，
/// 要按 JSON 值的类型分派，而 qi 侧的 JSON 接口没有类型查询。
/// （这条规则不是洁癖：agent 注册的函数工具已经在 `tools` 里，extra_body 里
/// 的 google_search 直接盖掉就是「开了联网搜索之后所有自定义工具静默消失」。）
///
/// 但**什么时候**合由 qi 决定 —— 合并位置决定键序，键序决定磁带键。
/// 单轮对话是「合完就发」，多候选是「合完再加 n」，两者不能在同一处统一做。
///
/// 句柄无效或请求体不合法时原样返回输入，不制造第二种失败路径
/// （真正的失败会在紧跟着的 交换 里报出来）。
#[no_mangle]
pub extern "C" fn qi_llm_merge_extra(
    session_handle: i64,
    request_json: *const c_char,
) -> *mut c_char {
    if request_json.is_null() {
        return crate::stdlib::qi_str::rc_cstr_from_string(String::new());
    }
    let original = unsafe { CStr::from_ptr(request_json) }
        .to_string_lossy()
        .to_string();
    let Ok(mut req_body) = serde_json::from_str::<Value>(&original) else {
        return crate::stdlib::qi_str::rc_cstr_from_string(original);
    };
    let pool = get_session_pool().lock().unwrap();
    let Some(session) = pool.get(&session_handle) else {
        return crate::stdlib::qi_str::rc_cstr_from_string(original);
    };
    session.inject_extra_params(&mut req_body);
    crate::stdlib::qi_str::rc_cstr_from_string(req_body.to_string())
}

/// 一次对话完成后落账：追加历史 + 记用量 + 预算累进。三件事必须在**同一把锁**
/// 里做完 —— 分成三个 FFI 的话，两个 goroutine 并发对话就能交错出「历史里
/// 有 user 没有对应 assistant」的状态，而历史版本号是流式提交做 CAS 的依据。
///
/// `user_msg_json` / `assistant_msg_json` 传空串表示这一条不入历史
/// （嵌入就不入）。用量三个数由 qi 从响应体里按 provider 提取后传进来。
///
/// `total_tokens` 传**负数**表示这次不动用量也不记账，只写历史。
/// 多候选在 anthropic/gemini 上会退化成串行 n 次请求：每次各自记账（跟原实现
/// 一样，计费确实是 n 次），但历史只在最后写一次、且只写第一个候选。
/// 没有这个「只写历史」的档位，最后那次落账会把 最近用量 冲成 0。
#[no_mangle]
pub extern "C" fn qi_llm_commit(
    session_handle: i64,
    user_msg_json: *const c_char,
    assistant_msg_json: *const c_char,
    prompt_tokens: i64,
    completion_tokens: i64,
    total_tokens: i64,
) -> i64 {
    let parse_msg = |p: *const c_char| -> Option<Value> {
        if p.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().to_string();
        if s.trim().is_empty() {
            return None;
        }
        serde_json::from_str(&s).ok()
    };
    let user_msg = parse_msg(user_msg_json);
    let assistant_msg = parse_msg(assistant_msg_json);

    let mut pool = get_session_pool().lock().unwrap();
    let Some(session) = pool.get_mut(&session_handle) else {
        return 0;
    };
    let mut touched = false;
    if let Some(m) = user_msg {
        session.历史.push(m);
        touched = true;
    }
    if let Some(m) = assistant_msg {
        session.历史.push(m);
        touched = true;
    }
    if touched {
        session.历史版本 += 1;
    }
    if total_tokens >= 0 {
        session.最近用量 = (prompt_tokens, completion_tokens, total_tokens);
        session.累计用量 += total_tokens;
    }
    1
}

/// 记一次**提示缓存**用量：cache read / cache write 两个 token 数。
///
/// ## 为什么是单独一个 FFI，而不是给 qi_llm_commit 加两个参数
///
/// 1. `qi_llm_commit` 的签名是 **ABI**。已经编译出去的 .qi（qi-harness、AIOne
///    那批课件产物）按六参调它，加参数就是让它们全部当场崩。
/// 2. 缓存计数跟「写历史」正交。落账 有三个档位（写历史+记账 / 只记账 /
///    只写历史，靠 total<0 区分），缓存量在这三种里都可能有也可能没有；
///    塞进同一个调用只会让那张真值表再翻一倍。
/// 3. 它不参与 历史版本 的 CAS —— 落账 之所以必须三件事一把锁，是因为流式
///    提交拿 历史版本 做 compare-and-swap；缓存计数没有这个约束，
///    单独一把锁不会制造新的交错状态。
///
/// 负数一律当没写（跟 落账 的 total<0 同一个约定）。会话不存在返回 0。
#[no_mangle]
pub extern "C" fn qi_llm_record_cache(
    session_handle: i64,
    cache_read: i64,
    cache_write: i64,
) -> i64 {
    if cache_read < 0 || cache_write < 0 {
        return 0;
    }
    let mut pool = get_session_pool().lock().unwrap();
    let Some(session) = pool.get_mut(&session_handle) else {
        return 0;
    };
    session.last_cache = (cache_read, cache_write);
    session.cache_read_total += cache_read;
    session.cache_write_total += cache_write;
    // 预算口径**故意不动**：累计用量 仍然只累加各家 usage 的 total。
    // Anthropic 的 input_tokens 不含 cache_read（DeepSeek 的 prompt_tokens 含），
    // 所以「真实输入量」在 Anthropic 上确实是 p + cache_read。但改 累计用量
    // 会静默改掉所有已有会话的预算行为，那是另一个决定，留给调用方自己加。
    1
}

/// 提示缓存用量，JSON 串
/// `{"read":..,"write":..,"read_total":..,"write_total":..}`。
/// read/write 是**最近一次**请求的，_total 是会话累计。会话不存在 → 全 0。
#[no_mangle]
pub extern "C" fn qi_llm_cache_usage(session_handle: i64) -> *mut c_char {
    let pool = get_session_pool().lock().unwrap();
    let (r, w, rt, wt) = pool
        .get(&session_handle)
        .map(|s| {
            (
                s.last_cache.0,
                s.last_cache.1,
                s.cache_read_total,
                s.cache_write_total,
            )
        })
        .unwrap_or((0, 0, 0, 0));
    let text = json!({"read": r, "write": w, "read_total": rt, "write_total": wt}).to_string();
    crate::stdlib::qi_str::rc_cstr_from_string(text)
}

/// 最近一次请求的提示缓存命中率，**百分比整数**（0-100，向下取整）。
///
/// 分母取「这次请求实际读进去的提示 token 总量」。各家 usage 的口径不同：
/// - Anthropic：`input_tokens` **不含** cache_read / cache_creation，所以
///   分母 = prompt + read + write。
/// - DeepSeek / OpenAI：`prompt_tokens` **已含** 命中部分，分母 = prompt。
///
/// 两种口径靠一条判据分开：prompt < read 只可能出现在「不含」那一家。
/// 猜错的代价只是这个观测数字偏一点，不影响记账 —— 记账走 累计用量。
/// 分母为 0（没请求过 / 会话不存在）返回 0。
#[no_mangle]
pub extern "C" fn qi_llm_cache_hit_rate(session_handle: i64) -> i64 {
    let pool = get_session_pool().lock().unwrap();
    let Some(session) = pool.get(&session_handle) else {
        return 0;
    };
    let prompt = session.最近用量.0;
    let (read, write) = session.last_cache;
    let total = if prompt < read {
        prompt + read + write
    } else {
        prompt.max(read + write)
    };
    if total <= 0 {
        return 0;
    }
    read * 100 / total
}

// ───────────────── LLM 磁带（录制 / 回放 / 缓存） ─────────────────
//
// 把 请求→响应 落到一个 JSON 文件，键 = 规范化请求体的哈希。核心价值：
// LLM 的非确定性让 agent 代码没法测；回放模式下同一请求返回同一录制响应 ——
// 测试可断言、CI 可跑、离线免费。零语法改动，全靠环境变量开关（见 请求响应）。

/// 环境变量任一为 "1"/"true"/"yes"（大小写不敏感）则视为开。
fn env_flag_enabled(名单: &[&str]) -> bool {
    名单.iter().any(|k| {
        std::env::var(k)
            .map(|v| {
                let v = v.trim().to_ascii_lowercase();
                v == "1" || v == "true" || v == "yes" || v == "on"
            })
            .unwrap_or(false)
    })
}

mod 磁带 {
    use super::*;
    use std::collections::hash_map::DefaultHasher;
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    use std::sync::OnceLock;

    static TAPE_STORE: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();

    fn tape_path() -> String {
        std::env::var("QI_LLM_TAPE").unwrap_or_else(|_| "llm_tape.json".to_string())
    }

    /// 首次访问时从磁带文件加载到内存（文件不存在 → 空表）。
    fn tape_store() -> &'static Mutex<HashMap<String, Value>> {
        TAPE_STORE.get_or_init(|| {
            let map = std::fs::read_to_string(tape_path())
                .ok()
                .and_then(|s| serde_json::from_str::<HashMap<String, Value>>(&s).ok())
                .unwrap_or_default();
            Mutex::new(map)
        })
    }

    /// 递归按键名排序，让「同样的内容」只有一种序列化文本。
    ///
    /// 数组**不排序** —— JSON 数组里顺序有语义（messages 就是对话顺序）。
    fn sort_json_keys(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut 项: Vec<(&String, &Value)> = m.iter().collect();
                项.sort_by(|a, b| a.0.cmp(b.0));
                let mut 出 = serde_json::Map::new();
                for (k, val) in 项 {
                    出.insert(k.clone(), sort_json_keys(val));
                }
                Value::Object(出)
            }
            Value::Array(a) => Value::Array(a.iter().map(sort_json_keys).collect()),
            其他 => 其他.clone(),
        }
    }

    /// 请求体 → 稳定键。**递归排序键名之后**再序列化哈希；剔除 stream 字段
    /// （键只由内容决定）。流式录制/回放在此键上再加 "stream:" 前缀
    /// （见 流式磁带键），与非流式键空间隔离——两者的值形状不同。
    ///
    /// 为什么要排序：qi-runtime 的 serde_json 开着 **preserve_order**，Map 是
    /// IndexMap，键序 = 插入序。于是「构造请求体时字段的插入顺序」直接进了
    /// 哈希 —— 内容一模一样的请求，只要哪天代码里换了两行字段的先后，磁带
    /// 就整体 miss。这个雷埋在 llm_ffi 每一次改请求形状的路上。
    pub fn request_key(请求体: &Value) -> String {
        let mut v = 请求体.clone();
        if let Value::Object(ref mut m) = v {
            m.remove("stream");
        }
        hash_str(&serde_json::to_string(&sort_json_keys(&v)).unwrap_or_default())
    }

    /// 2.0 之前的键：不排序，直接按插入序序列化。
    ///
    /// **只用于读**。已经录好的磁带全是这个键 —— AIOne 线上判分就在断网只读
    /// 挂载 课堂磁带.json 回放（105 条），换键等于当场判分全挂。所以读的时候
    /// 先查新键、再回退旧键，写只写新键：老磁带照常命中，新录的从此与字段
    /// 顺序无关。等老磁带重录完，这个函数和回退分支一起删。
    pub fn legacy_request_key(请求体: &Value) -> String {
        let mut v = 请求体.clone();
        if let Value::Object(ref mut m) = v {
            m.remove("stream");
        }
        hash_str(&serde_json::to_string(&v).unwrap_or_default())
    }

    fn hash_str(s: &str) -> String {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        format!("{:016x}", h.finish())
    }

    /// 按请求体取磁带：先新键，miss 再回退旧键。`前缀` 给流式用（"stream:"）。
    pub fn get_compat(请求体: &Value, 前缀: &str) -> Option<Value> {
        get(&format!("{}{}", 前缀, request_key(请求体)))
            .or_else(|| get(&format!("{}{}", 前缀, legacy_request_key(请求体))))
    }

    pub fn get(键: &str) -> Option<Value> {
        tape_store().lock().unwrap().get(键).cloned()
    }

    /// 存入内存并即时落盘（测试量级下整写没问题；漂亮打印方便人读 diff）。
    pub fn put(键: &str, 响应体: &Value) {
        let mut m = tape_store().lock().unwrap();
        m.insert(键.to_string(), 响应体.clone());
        if let Ok(s) = serde_json::to_string_pretty(&*m) {
            let _ = std::fs::write(tape_path(), s);
        }
    }
}

#[cfg(test)]
mod 磁带键测试 {
    use super::磁带;
    use serde_json::json;

    /// 内容相同、字段插入顺序不同 —— 新键必须一样。
    ///
    /// 这正是旧键做不到的事：qi-runtime 开着 serde_json 的 preserve_order，
    /// Map 是 IndexMap，插入序直接进哈希。改一行字段先后就让整盘磁带 miss。
    #[test]
    fn test_field_order_independent_key() {
        let mut 甲 = serde_json::Map::new();
        甲.insert("model".into(), json!("m"));
        甲.insert("messages".into(), json!([{"role":"user","content":"hi"}]));
        甲.insert("temperature".into(), json!(0.5));

        let mut 乙 = serde_json::Map::new();
        乙.insert("temperature".into(), json!(0.5));
        乙.insert("messages".into(), json!([{"role":"user","content":"hi"}]));
        乙.insert("model".into(), json!("m"));

        let 甲 = serde_json::Value::Object(甲);
        let 乙 = serde_json::Value::Object(乙);
        assert_eq!(
            磁带::request_key(&甲),
            磁带::request_key(&乙),
            "新键该与字段顺序无关"
        );
        assert_ne!(
            磁带::legacy_request_key(&甲),
            磁带::legacy_request_key(&乙),
            "旧键本来就受插入序影响；这条断言坏了说明 preserve_order 被关了，\
             那回退分支就没必要留了"
        );
    }

    /// 嵌套对象里的键序同样不能影响结果。
    #[test]
    fn test_nested_obj_sorted() {
        let 甲 = json!({"a": {"x": 1, "y": 2}, "b": [{"p": 1, "q": 2}]});
        let mut 内 = serde_json::Map::new();
        内.insert("y".into(), json!(2));
        内.insert("x".into(), json!(1));
        let mut 元 = serde_json::Map::new();
        元.insert("q".into(), json!(2));
        元.insert("p".into(), json!(1));
        let mut 乙 = serde_json::Map::new();
        乙.insert(
            "b".into(),
            serde_json::Value::Array(vec![serde_json::Value::Object(元)]),
        );
        乙.insert("a".into(), serde_json::Value::Object(内));
        assert_eq!(
            磁带::request_key(&甲),
            磁带::request_key(&serde_json::Value::Object(乙))
        );
    }

    /// **数组顺序必须仍然影响键** —— messages 是对话顺序，调换了就是另一个请求。
    #[test]
    fn test_array_order_matters() {
        let 甲 =
            json!({"messages": [{"role":"user","content":"1"}, {"role":"user","content":"2"}]});
        let 乙 =
            json!({"messages": [{"role":"user","content":"2"}, {"role":"user","content":"1"}]});
        assert_ne!(磁带::request_key(&甲), 磁带::request_key(&乙));
    }

    /// stream 字段照旧不进键。
    #[test]
    fn test_stream_field_excluded_from_key() {
        let 甲 = json!({"model": "m", "stream": true});
        let 乙 = json!({"model": "m"});
        assert_eq!(磁带::request_key(&甲), 磁带::request_key(&乙));
        assert_eq!(磁带::legacy_request_key(&甲), 磁带::legacy_request_key(&乙));
    }
}

// ───────────────── Provider 形状单元测试（不打网络） ─────────────────
//
// Anthropic / Gemini 无可用 key，不做 e2e；此处断言按 provider 分支构造出的
// 请求体 JSON 符合各自官方规范形状，以及响应归一化/用量提取正确。

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::io::Write;
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    fn make_test_session(提供商: &str) -> LlmSession {
        let mut 会话 = LlmSession::new(
            "https://example.com".to_string(),
            "test-model".to_string(),
            Some("test-key".to_string()),
        );
        会话.提供商 = 提供商.to_string();
        会话
    }

    fn register_test_tool(会话: &mut LlmSession) {
        会话.工具列表.push(json!({
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": "查天气",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }
        }));
    }

    fn start_sse_server(
        响应体: &'static str, 请求数: usize, 响应前等待: Duration
    ) -> String {
        let 监听 = TcpListener::bind("127.0.0.1:0").unwrap();
        let 地址 = 监听.local_addr().unwrap();
        thread::spawn(move || {
            for _ in 0..请求数 {
                let (mut 连接, _) = 监听.accept().unwrap();
                let mut 缓冲 = [0u8; 8192];
                let _ = 连接.read(&mut 缓冲);
                if !响应前等待.is_zero() {
                    thread::sleep(响应前等待);
                }
                let 响应 = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    响应体.len(),
                    响应体
                );
                let _ = 连接.write_all(响应.as_bytes());
                let _ = 连接.flush();
            }
        });
        format!("http://{}", 地址)
    }

    /// QI_LLM_REPLAY 等磁带开关是进程级环境变量，并行测试间会互相污染：
    /// 设/删开关的测试 与 真打 mock 网络的测试 必须共持这把锁串行化。
    fn env_lock() -> &'static Mutex<()> {
        static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        ENV_LOCK.get_or_init(|| Mutex::new(()))
    }

    /// 非流式 JSON mock：一次性 HTTP 服务，回 application/json 响应体，
    /// 并把收到的请求体 JSON 发回给测试断言（如 "n" 字段）。
    fn start_json_server(响应体: String) -> (String, std::sync::mpsc::Receiver<Value>) {
        let 监听 = TcpListener::bind("127.0.0.1:0").unwrap();
        let 地址 = 监听.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let (mut 连接, _) = 监听.accept().unwrap();
            let mut 缓冲 = [0u8; 16384];
            let 数量 = 连接.read(&mut 缓冲).unwrap_or(0);
            let 请求 = String::from_utf8_lossy(&缓冲[..数量]);
            let 请求体 = 请求.split("\r\n\r\n").nth(1).unwrap_or("{}");
            let _ = tx.send(serde_json::from_str::<Value>(请求体).unwrap_or(json!({})));
            let 响应 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                响应体.len(),
                响应体
            );
            let _ = 连接.write_all(响应.as_bytes());
            let _ = 连接.flush();
        });
        (format!("http://{}", 地址), rx)
    }

    fn start_hanging_sse_server() -> String {
        let 监听 = TcpListener::bind("127.0.0.1:0").unwrap();
        let 地址 = 监听.local_addr().unwrap();
        thread::spawn(move || {
            let (mut 连接, _) = 监听.accept().unwrap();
            let mut 缓冲 = [0u8; 8192];
            let _ = 连接.read(&mut 缓冲);
            let _ = 连接.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            let _ = 连接.flush();
            thread::sleep(Duration::from_secs(3));
        });
        format!("http://{}", 地址)
    }

    fn create_test_session(端点: &str) -> i64 {
        let endpoint = CString::new(端点).unwrap();
        let model = CString::new("test-model").unwrap();
        qi_llm_create_session(endpoint.as_ptr(), model.as_ptr(), std::ptr::null())
    }

    fn open_v2_stream(会话: i64, 请求: Value) -> i64 {
        let 请求 = CString::new(请求.to_string()).unwrap();
        qi_llm_stream_v2_open(会话, 请求.as_ptr())
    }

    fn take_c_string(指针: *mut c_char) -> String {
        assert!(!指针.is_null());
        let 文本 = unsafe { CStr::from_ptr(指针) }
            .to_string_lossy()
            .to_string();
        qi_llm_free_string(指针);
        文本
    }

    fn read_until_terminal(流: i64) -> Vec<Value> {
        let mut 事件 = Vec::new();
        loop {
            let 文本 = take_c_string(qi_llm_stream_v2_next_event(流));
            if 文本.is_empty() {
                break;
            }
            let 值: Value = serde_json::from_str(&文本).unwrap();
            let 终止 = matches!(
                值["type"].as_str(),
                Some("response.completed" | "error" | "cancelled")
            );
            事件.push(值);
            if 终止 {
                break;
            }
        }
        事件
    }

    fn ok_sse_payload() -> &'static str {
        concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        )
    }

    #[test]
    fn test_stream_v2_ok_usage_commit() {
        let 端点 = start_sse_server(ok_sse_payload(), 1, Duration::ZERO);
        let 会话 = create_test_session(&端点);
        let 流 = open_v2_stream(会话, json!({"prompt": "hi"}));
        assert!(流 > 0);
        let 事件 = read_until_terminal(流);
        let 类型: Vec<_> = 事件.iter().map(|v| v["type"].as_str().unwrap()).collect();
        assert_eq!(
            类型,
            vec![
                "response.started",
                "text.delta",
                "usage",
                "response.completed"
            ]
        );
        assert_eq!(
            qi_llm_get_history_count(会话),
            0,
            "close/完成前不得自动提交"
        );
        assert_eq!(qi_llm_history_revision(会话), 0);
        assert_eq!(qi_llm_stream_v2_commit(流, 0), 1);
        assert_eq!(qi_llm_get_history_count(会话), 2);
        assert_eq!(qi_llm_budget_used(会话), 5);
        assert_eq!(qi_llm_stream_v2_close(流), 1);
        qi_llm_close_session(会话);
    }

    #[test]
    fn test_stream_v2_handle_non_enumerable() {
        let 监听 = TcpListener::bind("127.0.0.1:0").unwrap();
        let 端点 = format!("http://{}", 监听.local_addr().unwrap());
        drop(监听);
        let 会话 = create_test_session(&端点);
        let mut 句柄列表 = Vec::new();

        for i in 0..8 {
            let 句柄 = open_v2_stream(会话, json!({"prompt": format!("request-{i}")}));
            assert!(句柄 > 0);
            assert!(!句柄列表.contains(&句柄), "关闭后的句柄不得复用");
            句柄列表.push(句柄);
            assert_eq!(qi_llm_stream_v2_close(句柄), 1);
            assert_eq!(qi_llm_stream_v2_close(句柄), -1, "旧句柄必须保持失效");
            let snapshot: Value =
                serde_json::from_str(&take_c_string(qi_llm_stream_v2_snapshot(句柄))).unwrap();
            assert_eq!(snapshot["state"], json!("invalid"));
        }

        assert!(
            句柄列表.windows(2).any(|pair| pair[1] != pair[0] + 1),
            "stream-v2 句柄不得是可枚举的递增序列"
        );
        qi_llm_close_session(会话);
    }

    #[test]
    fn test_stream_v2_max_tokens_prop() {
        let 监听 = TcpListener::bind("127.0.0.1:0").unwrap();
        let 地址 = 监听.local_addr().unwrap();
        监听.set_nonblocking(true).unwrap();
        let 会话 = create_test_session(&format!("http://{}", 地址));

        assert_eq!(
            open_v2_stream(会话, json!({"prompt": "zero", "max_tokens": 0})),
            -1
        );
        assert_eq!(
            open_v2_stream(会话, json!({"prompt": "negative", "max_tokens": -1})),
            -1
        );
        assert_eq!(
            open_v2_stream(
                会话,
                json!({"prompt": "too-large", "max_tokens": i32::MAX as i64 + 1})
            ),
            -1
        );
        thread::sleep(Duration::from_millis(30));
        assert!(监听.accept().is_err(), "非法 max_tokens 不得触发网络连接");

        监听.set_nonblocking(false).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let (mut 连接, _) = 监听.accept().unwrap();
            let mut 缓冲 = [0u8; 8192];
            let 数量 = 连接.read(&mut 缓冲).unwrap();
            let 请求 = String::from_utf8_lossy(&缓冲[..数量]);
            let 请求体 = 请求.split("\r\n\r\n").nth(1).unwrap_or("");
            tx.send(serde_json::from_str::<Value>(请求体).unwrap())
                .unwrap();
            let 响应体 = ok_sse_payload();
            let 响应 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                响应体.len(), 响应体
            );
            连接.write_all(响应.as_bytes()).unwrap();
        });
        let 流 = open_v2_stream(会话, json!({"prompt": "bounded", "max_tokens": 7}));
        assert!(流 > 0);
        let 请求体 = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(请求体["max_tokens"], json!(7));
        read_until_terminal(流);
        qi_llm_stream_v2_close(流);
        qi_llm_close_session(会话);
    }

    #[test]
    fn test_stream_v2_tool_deltas_normalized() {
        let 体 = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"weather\",\"arguments\":\"{\\\"city\\\":\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Paris\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let 端点 = start_sse_server(体, 1, Duration::ZERO);
        let 会话 = create_test_session(&端点);
        let 流 = open_v2_stream(会话, json!({"prompt": "weather", "tools": true}));
        let 事件 = read_until_terminal(流);
        let 工具事件: Vec<_> = 事件
            .iter()
            .filter(|v| v["type"] == json!("tool_call.delta"))
            .collect();
        assert_eq!(工具事件.len(), 2);
        assert_eq!(工具事件[0]["payload"]["id"], json!("call_1"));
        assert_eq!(qi_llm_stream_v2_commit(流, 0), 1);
        let 历史: Value =
            serde_json::from_str(&take_c_string(qi_llm_get_history_json(会话))).unwrap();
        assert_eq!(
            历史[1]["tool_calls"][0]["function"]["name"],
            json!("weather")
        );
        assert_eq!(
            历史[1]["tool_calls"][0]["function"]["arguments"],
            json!("{\"city\":\"Paris\"}")
        );
        qi_llm_stream_v2_close(流);
        qi_llm_close_session(会话);
    }

    #[test]
    fn test_stream_v2_eof_without_done_errors() {
        let 体 = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
        let 端点 = start_sse_server(体, 1, Duration::ZERO);
        let 会话 = create_test_session(&端点);
        let 流 = open_v2_stream(会话, json!({"prompt": "hi"}));
        let 事件 = read_until_terminal(流);
        let 最后 = 事件.last().unwrap();
        assert_eq!(最后["type"], json!("error"));
        assert_eq!(最后["payload"]["code"], json!("unexpected_eof"));
        assert_eq!(qi_llm_stream_v2_commit(流, 0), -3);
        assert_eq!(qi_llm_get_history_count(会话), 0);
        qi_llm_stream_v2_close(流);
        qi_llm_close_session(会话);
    }

    #[test]
    fn test_stream_v2_cancel_wakes_read() {
        let 端点 = start_hanging_sse_server();
        let 会话 = create_test_session(&端点);
        let 流 = open_v2_stream(会话, json!({"prompt": "wait"}));
        let 首事件: Value =
            serde_json::from_str(&take_c_string(qi_llm_stream_v2_next_event(流))).unwrap();
        assert_eq!(首事件["type"], json!("response.started"));
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let 文本 = take_c_string(qi_llm_stream_v2_next_event(流));
            tx.send(文本).unwrap();
        });
        thread::sleep(Duration::from_millis(50));
        let 原因 = CString::new("test cancel").unwrap();
        assert_eq!(qi_llm_stream_v2_cancel(流, 原因.as_ptr()), 1);
        let 事件: Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_millis(500)).unwrap()).unwrap();
        assert_eq!(事件["type"], json!("cancelled"));
        assert_eq!(事件["payload"]["reason"], json!("test cancel"));
        qi_llm_stream_v2_close(流);
        qi_llm_close_session(会话);
    }

    #[test]
    fn test_stream_v2_timed_read_then_cancel() {
        let endpoint = start_sse_server(ok_sse_payload(), 1, Duration::from_millis(1200));
        let session = create_test_session(&endpoint);
        let stream = open_v2_stream(session, json!({"prompt": "wait"}));
        let start = Instant::now();
        let timeout_event: Value = serde_json::from_str(&take_c_string(
            qi_llm_stream_v2_next_event_timeout(stream, 40),
        ))
        .unwrap();
        assert_eq!(timeout_event["type"], json!("poll.timeout"));
        assert!(start.elapsed() < Duration::from_millis(800));

        let reason = CString::new("deadline").unwrap();
        assert_eq!(qi_llm_stream_v2_cancel(stream, reason.as_ptr()), 1);
        let terminal: Value = serde_json::from_str(&take_c_string(
            qi_llm_stream_v2_next_event_timeout(stream, 500),
        ))
        .unwrap();
        assert_eq!(terminal["type"], json!("cancelled"));
        assert_eq!(terminal["payload"]["reason"], json!("deadline"));
        assert_eq!(qi_llm_stream_v2_commit(stream, 0), -3);
        qi_llm_stream_v2_close(stream);
        qi_llm_close_session(session);
    }

    #[test]
    fn test_stream_v2_timeout_produces_error() {
        let endpoint = start_sse_server(ok_sse_payload(), 1, Duration::from_secs(5));
        let session = create_test_session(&endpoint);
        let key = CString::new("timeout_secs").unwrap();
        let value = CString::new("1").unwrap();
        assert_eq!(qi_llm_set_config(session, key.as_ptr(), value.as_ptr()), 1);
        let start = Instant::now();
        let stream = open_v2_stream(session, json!({"prompt": "timeout"}));
        let events = read_until_terminal(stream);
        assert_eq!(events.last().unwrap()["type"], json!("error"));
        assert!(start.elapsed() < Duration::from_secs(4));
        qi_llm_stream_v2_close(stream);
        qi_llm_close_session(session);
    }

    #[test]
    fn test_stream_v2_abort_version_conflict() {
        let 端点 = start_sse_server(ok_sse_payload(), 2, Duration::ZERO);
        let 会话 = create_test_session(&端点);

        let 放弃流 = open_v2_stream(会话, json!({"prompt": "abort"}));
        read_until_terminal(放弃流);
        assert_eq!(qi_llm_stream_v2_abort(放弃流), 1);
        assert_eq!(qi_llm_stream_v2_commit(放弃流, 0), -3);
        assert_eq!(qi_llm_get_history_count(会话), 0);

        let 冲突流 = open_v2_stream(会话, json!({"prompt": "conflict"}));
        read_until_terminal(冲突流);
        assert_eq!(qi_llm_clear_history(会话), 1);
        assert_eq!(qi_llm_history_revision(会话), 1);
        assert_eq!(qi_llm_stream_v2_commit(冲突流, 0), -2);
        assert_eq!(qi_llm_get_history_count(会话), 0);

        qi_llm_stream_v2_close(放弃流);
        qi_llm_stream_v2_close(冲突流);
        qi_llm_close_session(会话);
    }

    #[test]
    fn test_stream_v2_commit_abort_race() {
        for _ in 0..64 {
            let 会话 = create_test_session("http://127.0.0.1:43510");
            let 流 = ReliableStream::new(会话, 0, vec![json!({"role": "user", "content": "race"})]);
            {
                let mut 元数据 = 流.元数据.lock().unwrap();
                元数据.状态 = "completed".to_string();
                元数据.终止 = true;
                元数据.文本 = "winner".to_string();
            }
            let 句柄 = alloc_reliable_stream_handle();
            get_reliable_stream_pool().lock().unwrap().insert(句柄, 流);

            let 屏障 = Arc::new(std::sync::Barrier::new(3));
            let 提交屏障 = 屏障.clone();
            let 提交线程 = thread::spawn(move || {
                提交屏障.wait();
                qi_llm_stream_v2_commit(句柄, 0)
            });
            let 放弃屏障 = 屏障.clone();
            let 放弃线程 = thread::spawn(move || {
                放弃屏障.wait();
                qi_llm_stream_v2_abort(句柄)
            });
            屏障.wait();

            let 提交结果 = 提交线程.join().unwrap();
            let 放弃结果 = 放弃线程.join().unwrap();
            let snapshot: Value =
                serde_json::from_str(&take_c_string(qi_llm_stream_v2_snapshot(句柄))).unwrap();
            match (提交结果, 放弃结果) {
                (1, -2) => {
                    assert_eq!(qi_llm_get_history_count(会话), 2);
                    assert_eq!(qi_llm_history_revision(会话), 1);
                    assert_eq!(snapshot["committed"], json!(true));
                    assert_eq!(snapshot["aborted"], json!(false));
                }
                (-3, 1) => {
                    assert_eq!(qi_llm_get_history_count(会话), 0);
                    assert_eq!(qi_llm_history_revision(会话), 0);
                    assert_eq!(snapshot["committed"], json!(false));
                    assert_eq!(snapshot["aborted"], json!(true));
                }
                结果 => panic!("commit/abort 必须恰有一个成功，实际为 {结果:?}"),
            }

            assert_eq!(qi_llm_stream_v2_close(句柄), 1);
            qi_llm_close_session(会话);
        }
    }

    #[test]
    fn test_stream_v2_caps_and_reject_provider() {
        let 能力 = CString::new("stream_v2").unwrap();
        let 未知 = CString::new("stream_v3").unwrap();
        assert_eq!(qi_llm_runtime_capability(能力.as_ptr()), 1);
        assert_eq!(qi_llm_runtime_capability(未知.as_ptr()), 0);

        let 会话 = create_test_session("http://127.0.0.1:43510");
        let 键 = CString::new("provider").unwrap();
        let 值 = CString::new("anthropic").unwrap();
        assert_eq!(qi_llm_set_config(会话, 键.as_ptr(), 值.as_ptr()), 1);
        assert_eq!(open_v2_stream(会话, json!({"prompt": "unsupported"})), -2);
        qi_llm_close_session(会话);
    }

    // ── OpenAI（现状路径，回归保护） ──

    #[test]
    fn test_openai_request_body_shape() {
        let mut 会话 = make_test_session("openai");
        会话
            .配置
            .insert("system".to_string(), "你是助手".to_string());
        let 体 = 会话.build_request_body("你好", false, false);
        assert_eq!(体["model"], json!("test-model"));
        assert!(体["messages"].is_array());
        assert!(体["temperature"].is_number());
        assert!(体["max_tokens"].is_number());
        // system 注入为 messages 首条（OpenAI 形状）
        assert_eq!(体["messages"][0]["role"], json!("system"));
        assert_eq!(体["messages"][1]["role"], json!("user"));
        assert_eq!(体["messages"][1]["content"], json!("你好"));
        // 顶层不应有 anthropic/gemini 特有字段
        assert!(体.get("system").is_none());
        assert!(体.get("contents").is_none());
    }

    #[test]
    fn test_openai_endpoint_normalization() {
        let 会话 = make_test_session("openai");
        assert_eq!(
            会话.request_endpoint(),
            "https://example.com/chat/completions"
        );
        let 会话2 = LlmSession::new(
            "https://example.com/v1/chat/completions/".to_string(),
            "m".to_string(),
            None,
        );
        assert_eq!(
            会话2.request_endpoint(),
            "https://example.com/v1/chat/completions"
        );
    }

    // ── 对话多候选（OpenAI n 参数） ──

    #[test]
    fn test_multi_candidate_parse_choices() {
        // mock 一个带 3 个 choices 的非流式响应，断言全部候选都被解析（不再只看 choices[0]）
        let 响应 = json!({
            "choices": [
                {"index": 0, "message": {"role": "assistant", "content": "候选一"}},
                {"index": 1, "message": {"role": "assistant", "content": "候选二"}},
                {"index": 2, "message": {"role": "assistant", "content": Value::Null}}
            ]
        });
        let 候选 = LlmSession::extract_all_candidates(&响应).unwrap();
        // null content → 空串
        assert_eq!(候选, vec!["候选一", "候选二", ""]);
        // 缺 choices / choices 为空 → Err（不 panic）
        assert!(LlmSession::extract_all_candidates(&json!({})).is_err());
        assert!(LlmSession::extract_all_candidates(&json!({"choices": []})).is_err());
    }

    #[test]
    fn test_multi_candidate_ffi_request_n() {
        let _守卫 = env_lock().lock().unwrap();
        let 响应 = json!({
            "choices": [
                {"index": 0, "message": {"role": "assistant", "content": "床前明月光"}},
                {"index": 1, "message": {"role": "assistant", "content": "举头望明月"}},
                {"index": 2, "message": {"role": "assistant", "content": "低头思故乡"}}
            ],
            "usage": {"prompt_tokens": 5, "completion_tokens": 9, "total_tokens": 14}
        });
        let (端点, rx) = start_json_server(响应.to_string());
        let 会话 = create_test_session(&端点);
        let 提示 = CString::new("写一句诗").unwrap();

        let 文本 = take_c_string(qi_llm_chat_choices(会话, 提示.as_ptr(), 3));
        let 数组: Value = serde_json::from_str(&文本).expect("返回值必须是 JSON 数组文本");
        assert_eq!(数组, json!(["床前明月光", "举头望明月", "低头思故乡"]));

        // 请求体必须带 "n": 3（openai 家族一次请求多候选）
        let 请求体 = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(请求体["n"], json!(3));

        // 历史只进第一个候选（user + assistant 各一条，不分叉）
        assert_eq!(qi_llm_get_history_count(会话), 2);
        let 历史: Value =
            serde_json::from_str(&take_c_string(qi_llm_get_history_json(会话))).unwrap();
        assert_eq!(历史[0]["content"], json!("写一句诗"));
        assert_eq!(历史[1]["content"], json!("床前明月光"));

        // 用量照常记账（一次请求的 total）
        assert_eq!(qi_llm_budget_used(会话), 14);
        qi_llm_close_session(会话);
    }

    // ── extra_body 逃生口 ──

    #[test]
    fn test_extra_params_merge_new_keys() {
        let mut 会话 = make_test_session("openai");
        会话.配置.insert(
            "extra_body".to_string(),
            r#"{"enable_search": true, "reasoning_effort": "high"}"#.to_string(),
        );
        let 体 = 会话.build_request_body("金价多少", false, false);
        assert_eq!(体["enable_search"], json!(true));
        assert_eq!(体["reasoning_effort"], json!("high"));
        // 不碰原有字段
        assert_eq!(体["model"], json!("test-model"));
    }

    /// 这条是这个功能的全部要害：tools 键会撞。
    /// 覆盖语义 = 开了联网搜索之后 agent 的函数工具静默消失，不报错。
    #[test]
    fn test_extra_params_append_arrays() {
        let mut 会话 = make_test_session("openai");
        会话.工具列表 = vec![json!({"type": "function", "function": {"name": "查持仓"}})];
        会话.配置.insert(
            "extra_body".to_string(),
            r#"{"tools": [{"google_search": {}}]}"#.to_string(),
        );
        let 体 = 会话.build_request_body("我该加仓吗", false, true);
        let 工具 = 体["tools"].as_array().expect("tools 应当是数组");
        assert_eq!(工具.len(), 2, "自定义工具和内置搜索必须共存: {体:?}");
        assert_eq!(工具[0]["function"]["name"], json!("查持仓"));
        assert!(工具[1].get("google_search").is_some());
    }

    #[test]
    fn test_extra_params_ignore_empty_and_bad_json() {
        for 值 in ["", "   ", "不是JSON", "[1,2,3]", "\"字符串\""] {
            let mut 会话 = make_test_session("openai");
            会话.配置.insert("extra_body".to_string(), 值.to_string());
            let 体 = 会话.build_request_body("你好", false, false);
            assert_eq!(
                体.as_object().unwrap().len(),
                4,
                "值={值:?} 不该改变请求体形状"
            );
        }
    }

    // ── Anthropic Messages API ──

    #[test]
    fn test_anthropic_request_body_shape() {
        let mut 会话 = make_test_session("anthropic");
        会话
            .配置
            .insert("system".to_string(), "你是助手".to_string());
        会话.历史.push(json!({"role": "user", "content": "1+1=?"}));
        会话.历史.push(json!({"role": "assistant", "content": "2"}));
        let 体 = 会话.build_request_body("再加一", false, false);

        // 顶层 max_tokens 必填
        assert!(体["max_tokens"].is_i64(), "anthropic 必须有顶层 max_tokens");
        // system 在顶层，不进 messages
        assert_eq!(体["system"], json!("你是助手"));
        let 消息 = 体["messages"].as_array().unwrap();
        assert!(
            消息.iter().all(|m| m["role"] != json!("system")),
            "messages 里不得有 system role"
        );
        // 角色只有 user/assistant
        assert_eq!(消息[0]["role"], json!("user"));
        assert_eq!(消息[1]["role"], json!("assistant"));
        assert_eq!(消息[2]["role"], json!("user"));
        assert_eq!(体["model"], json!("test-model"));
        // 无 OpenAI 特有字段
        assert!(体.get("response_format").is_none());
        assert!(体.get("tool_choice").is_none());
    }

    #[test]
    fn test_anthropic_endpoint_and_image_block() {
        let mut 会话 = make_test_session("anthropic");
        assert_eq!(会话.request_endpoint(), "https://example.com/v1/messages");
        会话.端点 = "https://api.anthropic.com/v1".to_string();
        assert_eq!(
            会话.request_endpoint(),
            "https://api.anthropic.com/v1/messages"
        );

        // 图像：OpenAI 规范内容 → anthropic image + source(url)
        let 内容 = json!([
            {"type": "text", "text": "什么颜色?"},
            {"type": "image_url", "image_url": {"url": "https://img.example/red.png"}}
        ]);
        let 体 = 会话.build_request_body_with_content(Some(内容), false, false);
        let 块 = &体["messages"][0]["content"];
        assert_eq!(块[0]["type"], json!("text"));
        assert_eq!(块[1]["type"], json!("image"));
        assert_eq!(块[1]["source"]["type"], json!("url"));
        assert_eq!(块[1]["source"]["url"], json!("https://img.example/red.png"));
    }

    #[test]
    fn test_anthropic_tools_and_usage() {
        let mut 会话 = make_test_session("anthropic");
        register_test_tool(&mut 会话);
        let 体 = 会话.build_request_body("东京天气", false, true);
        let 工具 = &体["tools"][0];
        assert_eq!(工具["name"], json!("get_weather"));
        assert!(工具["input_schema"]["properties"]["city"].is_object());
        assert!(
            工具.get("function").is_none(),
            "anthropic 工具是平铺形状，无 function 包装"
        );

        // usage 认 input_tokens/output_tokens
        let 用量 = 会话.extract_usage(&json!({"usage": {"input_tokens": 3, "output_tokens": 5}}));
        assert_eq!(用量, (3, 5, 8));
    }

    #[test]
    fn test_anthropic_response_normalization() {
        let 会话 = make_test_session("anthropic");
        let 响应 = json!({
            "content": [
                {"type": "text", "text": "好的。"},
                {"type": "tool_use", "id": "tu_1", "name": "get_weather", "input": {"city": "东京"}}
            ],
            "stop_reason": "tool_use"
        });
        let 消息 = 会话.extract_message(&响应).unwrap();
        assert_eq!(消息["role"], json!("assistant"));
        assert_eq!(消息["content"], json!("好的。"));
        assert_eq!(消息["tool_calls"][0]["id"], json!("tu_1"));
        assert_eq!(
            消息["tool_calls"][0]["function"]["name"],
            json!("get_weather")
        );
        let 参数: Value = serde_json::from_str(
            消息["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(参数["city"], json!("东京"));
    }

    #[test]
    fn test_anthropic_tool_result_blocks() {
        let mut 会话 = make_test_session("anthropic");
        会话
            .历史
            .push(json!({"role": "user", "content": "东京天气"}));
        会话.历史.push(json!({
            "role": "assistant", "content": Value::Null,
            "tool_calls": [{"id": "tu_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"东京\"}"}}]
        }));
        会话
            .历史
            .push(json!({"role": "tool", "tool_call_id": "tu_1", "content": "晴 25 度"}));
        let 体 = 会话.build_continue_request_body(false);
        let 消息 = 体["messages"].as_array().unwrap();
        // assistant tool_calls → tool_use 块
        assert_eq!(消息[1]["content"][0]["type"], json!("tool_use"));
        assert_eq!(消息[1]["content"][0]["input"]["city"], json!("东京"));
        // tool 消息 → user + tool_result 块
        assert_eq!(消息[2]["role"], json!("user"));
        assert_eq!(消息[2]["content"][0]["type"], json!("tool_result"));
        assert_eq!(消息[2]["content"][0]["tool_use_id"], json!("tu_1"));
    }

    // ── Gemini generateContent ──

    #[test]
    fn test_gemini_request_body_shape() {
        let mut 会话 = make_test_session("gemini");
        会话
            .配置
            .insert("system".to_string(), "你是助手".to_string());
        会话.历史.push(json!({"role": "user", "content": "1+1=?"}));
        会话.历史.push(json!({"role": "assistant", "content": "2"}));
        let 体 = 会话.build_request_body("再加一", false, false);

        // 顶层 contents，role 映射 assistant → model
        let 内容 = 体["contents"].as_array().unwrap();
        assert_eq!(内容[0]["role"], json!("user"));
        assert_eq!(内容[1]["role"], json!("model"));
        assert_eq!(内容[2]["role"], json!("user"));
        assert_eq!(内容[2]["parts"][0]["text"], json!("再加一"));
        // systemInstruction 就位
        assert_eq!(
            体["systemInstruction"]["parts"][0]["text"],
            json!("你是助手")
        );
        // generationConfig 有 maxOutputTokens
        assert!(体["generationConfig"]["maxOutputTokens"].is_i64());
        assert!(体["generationConfig"]["temperature"].is_number());
        // 模型名走 URL，不在体内；无 OpenAI 字段
        assert!(体.get("model").is_none());
        assert!(体.get("messages").is_none());
        assert_eq!(
            会话.request_endpoint(),
            "https://example.com/models/test-model:generateContent"
        );
    }

    #[test]
    fn test_gemini_image_parts() {
        let 会话 = make_test_session("gemini");
        let 内容 = json!([
            {"type": "text", "text": "什么颜色?"},
            {"type": "image_url", "image_url": {"url": "https://img.example/red.png"}}
        ]);
        let 体 = 会话.build_request_body_with_content(Some(内容), false, false);
        let 部件 = &体["contents"][0]["parts"];
        assert_eq!(部件[0]["text"], json!("什么颜色?"));
        assert_eq!(
            部件[1]["file_data"]["file_uri"],
            json!("https://img.example/red.png")
        );
    }

    #[test]
    fn test_gemini_tool_defs() {
        let mut 会话 = make_test_session("gemini");
        register_test_tool(&mut 会话);
        let 体 = 会话.build_request_body("东京天气", false, true);
        let 声明 = &体["tools"][0]["functionDeclarations"][0];
        assert_eq!(声明["name"], json!("get_weather"));
        assert!(声明["parameters"]["properties"]["city"].is_object());
    }

    #[test]
    fn test_gemini_response_and_usage() {
        let 会话 = make_test_session("gemini");
        let 响应 = json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "答案是 3"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 7,
                "candidatesTokenCount": 4,
                "totalTokenCount": 11
            }
        });
        let 消息 = 会话.extract_message(&响应).unwrap();
        assert_eq!(消息["content"], json!("答案是 3"));
        assert_eq!(会话.extract_usage(&响应), (7, 4, 11));
    }

    #[test]
    fn test_set_config_switch_provider() {
        // 走 FFI 配置口：设置配置(会话,"provider","anthropic")
        let 句柄 = {
            let 会话 = LlmSession::new("https://example.com".into(), "m".into(), None);
            let mut 计数器 = get_session_counter().lock().unwrap();
            *计数器 += 1;
            let 句柄 = *计数器;
            get_session_pool().lock().unwrap().insert(句柄, 会话);
            句柄
        };
        let 键 = std::ffi::CString::new("provider").unwrap();
        let 值 = std::ffi::CString::new("Anthropic").unwrap();
        assert_eq!(qi_llm_set_config(句柄, 键.as_ptr(), 值.as_ptr()), 1);
        {
            let 池 = get_session_pool().lock().unwrap();
            assert_eq!(池.get(&句柄).unwrap().提供商, "anthropic"); // 大小写归一
        }
        qi_llm_close_session(句柄);
    }

    // ── 嵌入磁带（形状 + 回放，不打网络） ──

    #[test]
    fn test_embed_response_parse_shape() {
        // 正常 OpenAI 兼容形状：data[0].embedding
        let 体 = json!({"data": [{"embedding": [0.1, 0.2, -0.3]}]});
        let v = LlmSession::parse_embed_response(&体).unwrap();
        assert_eq!(v, vec![0.1, 0.2, -0.3]);
        // 缺字段 → Err（不 panic）
        assert!(LlmSession::parse_embed_response(&json!({"data": []})).is_err());
        assert!(LlmSession::parse_embed_response(&json!({})).is_err());
    }

    #[test]
    fn test_embed_tape_replay_offline() {
        // QI_LLM_REPLAY 是进程级开关，会误伤并行中真打 mock 网络的测试 —— 持环境锁串行化。
        let _守卫 = env_lock().lock().unwrap();
        // 磁带指向临时文件，避免污染工作目录；REPLAY 下命中即返回，绝不上网。
        let 临时 = std::env::temp_dir().join(format!(
            "qi_llm_embed_tape_test_{}.json",
            std::process::id()
        ));
        std::env::set_var("QI_LLM_TAPE", &临时);

        let 会话 = LlmSession::new(
            "https://example.com/v1".into(),
            "text-embedding-v4".into(),
            Some("k".into()),
        );
        // 键必须由与 嵌入 内部相同的请求体算出（{"model","input"}）
        let 请求体 = json!({ "model": "text-embedding-v4", "input": "小猫" });
        let 键 = 磁带::request_key(&请求体);
        磁带::put(&键, &json!({"data": [{"embedding": [1.0, 2.0, 3.0]}]}));

        std::env::set_var("QI_LLM_REPLAY", "1");
        let v = 会话.embed("小猫").expect("嵌入回放应命中磁带");
        std::env::remove_var("QI_LLM_REPLAY");

        assert_eq!(v, vec![1.0, 2.0, 3.0]);
        let _ = std::fs::remove_file(&临时);
    }

    // ── 流式磁带（录制/回放，不打网络） ──

    #[test]
    fn test_stream_tape_key_isolation() {
        let 请求体 = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "打字机"}],
            "stream": true
        });
        let 流键 = stream_tape_key(&请求体);
        assert!(流键.starts_with("stream:"));
        // 前缀之外与非流式键一致（请求键 已剔 stream 字段）
        assert_eq!(&流键["stream:".len()..], 磁带::request_key(&请求体));
        assert_ne!(流键, 磁带::request_key(&请求体));
    }

    #[test]
    fn test_stream_tape_record_replay() {
        // 磁带指到临时文件，避免污染工作目录
        let 临时 = std::env::temp_dir().join(format!(
            "qi_llm_stream_tape_test_{}.json",
            std::process::id()
        ));
        std::env::set_var("QI_LLM_TAPE", &临时);

        let 请求体 = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "夸夸小朋友"}],
            "stream": true
        });
        let 键 = stream_tape_key(&请求体);
        // 手工「录制」：存一条流式块列表
        磁带::put(&键, &json!(["你好", "，", "世界"]));

        // 「回放」：取出 → 解析 → 回放流逐块吐出、尽头 None
        let 值 = 磁带::get(&键).expect("磁带应命中");
        let (块列表, 工具调用) = parse_stream_tape_val(&值);
        assert!(工具调用.is_empty());
        let mut 流 = LlmStream::new_replay(1, "夸夸小朋友".into(), 块列表, 工具调用, false, false);
        assert_eq!(流.read_next_chunk().unwrap(), Some("你好".to_string()));
        assert_eq!(流.read_next_chunk().unwrap(), Some("，".to_string()));
        assert_eq!(流.read_next_chunk().unwrap(), Some("世界".to_string()));
        assert_eq!(流.read_next_chunk().unwrap(), None);
        assert_eq!(流.read_next_chunk().unwrap(), None, "尽头应稳定返回 None");
        // 累计 拼好完整内容（保存流历史 依赖它写会话历史）
        assert_eq!(流.累计, "你好，世界");

        let _ = std::fs::remove_file(&临时);
    }

    #[test]
    fn test_stream_tape_tool_calls_replay() {
        let 值 = json!({
            "chunks": ["我来查查"],
            "tool_calls": [{
                "id": "tc_1",
                "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"东京\"}"}
            }]
        });
        let (块列表, 工具调用) = parse_stream_tape_val(&值);
        assert_eq!(工具调用.len(), 1);
        let mut 流 = LlmStream::new_replay(1, "东京天气".into(), 块列表, 工具调用, true, false);
        assert_eq!(流.read_next_chunk().unwrap(), Some("我来查查".to_string()));
        assert_eq!(流.read_next_chunk().unwrap(), None);
        let 消息 = 流.assemble_assistant_msg();
        assert_eq!(消息["content"], json!("我来查查"));
        assert_eq!(消息["tool_calls"][0]["id"], json!("tc_1"));
        assert_eq!(
            消息["tool_calls"][0]["function"]["name"],
            json!("get_weather")
        );
        assert_eq!(
            消息["tool_calls"][0]["function"]["arguments"],
            json!("{\"city\":\"东京\"}")
        );
    }

    // ── 提示缓存计数 ──

    /// 建一个真在池子里的会话，返回句柄。缓存这几个 FFI 都要走会话池。
    fn pooled_session() -> i64 {
        let mut counter = get_session_counter().lock().unwrap();
        *counter += 1;
        let handle = *counter;
        drop(counter);
        get_session_pool().lock().unwrap().insert(
            handle,
            LlmSession::new("https://example.com".into(), "m".into(), None),
        );
        handle
    }

    #[test]
    fn record_cache_accumulates_and_leaves_budget_alone() {
        let h = pooled_session();
        // 预算口径必须纹丝不动：累计用量 只由 落账 推进
        assert_eq!(
            qi_llm_commit(h, std::ptr::null(), std::ptr::null(), 6, 4, 10),
            1
        );
        assert_eq!(qi_llm_record_cache(h, 120, 30), 1);
        assert_eq!(qi_llm_record_cache(h, 200, 0), 1);
        assert_eq!(qi_llm_budget_used(h), 10, "缓存量不许混进预算");

        let pool = get_session_pool().lock().unwrap();
        let s = pool.get(&h).unwrap();
        assert_eq!(s.last_cache, (200, 0), "last_cache 是最近一次，不是累计");
        assert_eq!(s.cache_read_total, 320);
        assert_eq!(s.cache_write_total, 30);
    }

    #[test]
    fn record_cache_ignores_negatives_and_bad_handles() {
        let h = pooled_session();
        assert_eq!(qi_llm_record_cache(h, -1, 5), 0);
        assert_eq!(qi_llm_record_cache(999_999_999, 1, 1), 0);
        let pool = get_session_pool().lock().unwrap();
        assert_eq!(pool.get(&h).unwrap().cache_read_total, 0);
    }

    #[test]
    fn cache_hit_rate_handles_both_provider_conventions() {
        // Anthropic：input_tokens 不含缓存 → 分母 = p + read + write
        let a = pooled_session();
        qi_llm_commit(a, std::ptr::null(), std::ptr::null(), 6, 4, 10);
        qi_llm_record_cache(a, 120, 30);
        assert_eq!(qi_llm_cache_hit_rate(a), 120 * 100 / 156);

        // DeepSeek/OpenAI：prompt_tokens 已含命中 → 分母 = p
        let d = pooled_session();
        qi_llm_commit(d, std::ptr::null(), std::ptr::null(), 100, 7, 107);
        qi_llm_record_cache(d, 64, 0);
        assert_eq!(qi_llm_cache_hit_rate(d), 64);

        // 没请求过 / 坏句柄 → 0，不除零
        let e = pooled_session();
        assert_eq!(qi_llm_cache_hit_rate(e), 0);
        assert_eq!(qi_llm_cache_hit_rate(-7), 0);
    }

    #[test]
    fn session_view_and_cache_usage_expose_the_counters() {
        let h = pooled_session();
        qi_llm_record_cache(h, 11, 22);

        let usage = unsafe { CStr::from_ptr(qi_llm_cache_usage(h)) }
            .to_string_lossy()
            .to_string();
        let v: Value = serde_json::from_str(&usage).unwrap();
        assert_eq!(v["read"], 11);
        assert_eq!(v["write"], 22);
        assert_eq!(v["read_total"], 11);
        assert_eq!(v["write_total"], 22);

        let view = unsafe { CStr::from_ptr(qi_llm_session_view(h)) }
            .to_string_lossy()
            .to_string();
        let v: Value = serde_json::from_str(&view).unwrap();
        assert_eq!(v["累计缓存读"], 11);
        assert_eq!(v["累计缓存写"], 22);
        // 累计用量 的语义没被动过
        assert_eq!(v["累计用量"], 0);
    }

    #[test]
    fn anthropic_prompt_cache_dual_breakpoints_and_auto_extraction() {
        let mut s = make_test_session("anthropic");
        s.配置
            .insert("system".into(), "You are a helpful agent.".into());
        s.配置.insert("prompt_cache".into(), "1".into());
        s.工具列表.push(json!({
            "type": "function",
            "function": {
                "name": "ping",
                "description": "ping",
                "parameters": {"type": "object"}
            }
        }));
        let body = s.build_request_body("hello", false, true);
        // Breakpoint 1a: system block
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        // Breakpoint 1b: last tool
        assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
        // Breakpoint 2: last message content block
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );

        // Auto cache usage extraction on Anthropic
        s.record_response_usage(&json!({
            "usage": {
                "input_tokens": 20,
                "output_tokens": 10,
                "cache_read_input_tokens": 180,
                "cache_creation_input_tokens": 50
            }
        }));
        assert_eq!(s.last_cache, (180, 50));
        assert_eq!(s.cache_read_total, 180);
        assert_eq!(s.cache_write_total, 50);

        // OpenAI / DeepSeek auto cache extraction
        let mut o = make_test_session("openai");
        o.record_response_usage(&json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 20,
                "total_tokens": 120,
                "prompt_tokens_details": {"cached_tokens": 80}
            }
        }));
        assert_eq!(o.last_cache, (80, 0));
    }

    #[test]
    fn anthropic_split_system_dynamic_preserves_cache_block() {
        let mut s = make_test_session("anthropic");
        s.配置.insert("system".into(), "Static rules.".into());
        s.配置
            .insert("system_dynamic".into(), "Current time: 2026-12-16".into());
        s.配置.insert("prompt_cache".into(), "1".into());
        let body = s.build_request_body("hi", false, false);
        let blocks = body["system"].as_array().expect("system should be array");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["text"], "Static rules.");
        assert_eq!(blocks[0]["cache_control"]["type"], "ephemeral");
        assert_eq!(blocks[1]["text"], "Current time: 2026-12-16");
        assert!(blocks[1].get("cache_control").is_none());

        // Without prompt_cache, static + dynamic join cleanly
        s.配置.insert("prompt_cache".into(), "0".into());
        let body2 = s.build_request_body("hi", false, false);
        assert_eq!(body2["system"], "Static rules.\n\nCurrent time: 2026-12-16");
    }

    #[test]
    fn openai_and_gemini_append_system_dynamic_at_suffix() {
        let mut o = make_test_session("openai");
        o.配置.insert("system".into(), "Static prefix.".into());
        o.配置
            .insert("system_dynamic".into(), "Turn context.".into());
        let obody = o.build_request_body("hi", false, false);
        assert_eq!(obody["messages"][0]["role"], "system");
        assert_eq!(
            obody["messages"][0]["content"],
            "Static prefix.\n\nTurn context."
        );

        let mut g = make_test_session("gemini");
        g.配置.insert("system".into(), "Static prefix.".into());
        g.配置
            .insert("system_dynamic".into(), "Turn context.".into());
        let gbody = g.build_request_body("hi", false, false);
        assert_eq!(
            gbody["systemInstruction"]["parts"][0]["text"],
            "Static prefix.\n\nTurn context."
        );
    }

    #[test]
    fn send_request_aborts_immediately_when_cancel_token_triggered() {
        use crate::stdlib::cancel_ffi::{qi_cancel_free, qi_cancel_new, qi_cancel_trigger};
        use std::ffi::CString;

        let tok = qi_cancel_new();
        let reason = CString::new("user_cancelled").unwrap();
        assert_eq!(qi_cancel_trigger(tok, reason.as_ptr()), 1);

        let mut s = make_test_session("openai");
        s.配置.insert("cancel_token".into(), tok.to_string());
        let body = s.build_request_body("hello", false, false);
        let err = s.send_request_body(body).unwrap_err();
        assert!(err.contains("请求已取消"), "unexpected err: {err}");
        assert!(err.contains("user_cancelled"), "unexpected err: {err}");
        assert_eq!(qi_cancel_free(tok), 1);
    }
}
