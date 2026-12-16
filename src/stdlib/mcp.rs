//! MCP服务器模块 (Model Context Protocol Server Module)
//!
//! 提供 MCP 服务器功能的中文接口
//! Provides MCP server capabilities with Chinese interface

#![allow(non_snake_case)]

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::HashMap;

/// MCP错误
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("服务器错误: {0}")]
    ServerError(String),

    #[error("工具错误: {0}")]
    ToolError(String),

    #[error("资源错误: {0}")]
    ResourceError(String),

    #[error("提示错误: {0}")]
    PromptError(String),

    #[error("协议错误: {0}")]
    ProtocolError(String),

    #[error("JSON错误: {0}")]
    JsonError(String),

    #[error("传输错误: {0}")]
    TransportError(String),

    #[error("无效参数: {0}")]
    InvalidParam(String),
}

pub type McpResult<T> = Result<T, McpError>;

/// 工具参数定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolParam {
    /// 参数名称
    pub name: String,
    /// 参数类型 (string, number, boolean, object, array)
    pub kind: String,
    /// 参数描述
    pub description: String,
    /// 是否必需
    pub required: bool,
    /// 默认值
    pub default_value: Option<JsonValue>,
}

impl ToolParam {
    /// 创建新的工具参数
    pub fn new(name: String, kind: String, description: String, required: bool) -> Self {
        Self {
            name,
            kind,
            description,
            required,
            default_value: None,
        }
    }

    /// 设置默认值
    pub fn set_default_value(mut self, default_value: JsonValue) -> Self {
        self.default_value = Some(default_value);
        self
    }
}

/// 工具回调函数类型
pub type ToolCallbackFn =
    Box<dyn Fn(&HashMap<String, JsonValue>) -> McpResult<JsonValue> + Send + Sync>;

/// MCP工具定义
#[derive(Clone)]
pub struct McpTool {
    /// 工具名称
    pub name: String,
    /// 工具描述
    pub description: String,
    /// 参数列表
    pub param_list: Vec<ToolParam>,
    /// 工具实现函数 (参数 -> 结果)
    pub handler_fn: Option<fn(&HashMap<String, JsonValue>) -> McpResult<JsonValue>>,
    /// 工具回调ID (用于从Qi语言层设置回调, 旧字符串方式)
    pub callback_id: Option<String>,
    /// 工具回调闭包对象指针 (Qi 闭包对象地址, 用于stdio服务器直接调用)
    /// 对象布局: [fn_ptr_at_offset_0, env_slots...]
    /// 调用: trampoline(env=obj_ptr, args_json) → result_str
    pub callback_ptr: Option<usize>,
    /// 原始 inputSchema 覆盖 (Qi 层直接给出完整 JSON Schema 字符串时使用)。
    /// 存在时 转为Schema 直接采用它, 不再从 参数列表 重建。
    pub raw_input_schema: Option<JsonValue>,
}

impl std::fmt::Debug for McpTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MCP工具")
            .field("名称", &self.name)
            .field("描述", &self.description)
            .field("参数列表", &self.param_list)
            .field("执行函数", &self.handler_fn.is_some())
            .field("回调ID", &self.callback_id)
            .field("回调指针", &self.callback_ptr)
            .field("原始输入schema", &self.raw_input_schema.is_some())
            .finish()
    }
}

impl McpTool {
    /// 创建新工具
    pub fn new(name: String, description: String) -> Self {
        Self {
            name,
            description,
            param_list: Vec::new(),
            handler_fn: None,
            callback_id: None,
            callback_ptr: None,
            raw_input_schema: None,
        }
    }

    /// 设置回调ID
    pub fn set_callback_id(mut self, callback_id: String) -> Self {
        self.callback_id = Some(callback_id);
        self
    }

    /// 设置回调闭包对象指针 (Qi 闭包对象地址)
    pub fn set_callback_ptr(mut self, ptr: usize) -> Self {
        self.callback_ptr = Some(ptr);
        self
    }

    /// 添加参数
    pub fn add_param(mut self, params: ToolParam) -> Self {
        self.param_list.push(params);
        self
    }

    /// 设置执行函数
    pub fn set_handler(
        mut self,
        func: fn(&HashMap<String, JsonValue>) -> McpResult<JsonValue>,
    ) -> Self {
        self.handler_fn = Some(func);
        self
    }

    /// 执行工具
    pub fn execute(&self, params: &HashMap<String, JsonValue>) -> McpResult<JsonValue> {
        // 验证必需参数
        for ToolParam in &self.param_list {
            if ToolParam.required && !params.contains_key(&ToolParam.name) {
                return Err(McpError::ToolError(format!(
                    "缺少必需参数: {}",
                    ToolParam.name
                )));
            }
        }

        // 执行函数
        match self.handler_fn {
            Some(func) => func(params),
            None => Err(McpError::ToolError("工具未实现执行函数".to_string())),
        }
    }

    /// 转换为JSON Schema格式
    pub fn to_schema(&self) -> JsonValue {
        // 若 Qi 层已给出完整 inputSchema 字符串, 直接采用它。
        if let Some(schema) = &self.raw_input_schema {
            return serde_json::json!({
                "name": self.name,
                "description": self.description,
                "inputSchema": schema
            });
        }

        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();

        for params in &self.param_list {
            let mut param_schema = serde_json::Map::new();
            param_schema.insert("type".to_string(), JsonValue::String(params.kind.clone()));
            param_schema.insert(
                "description".to_string(),
                JsonValue::String(params.description.clone()),
            );

            if let Some(ref default_value) = params.default_value {
                param_schema.insert("default".to_string(), default_value.clone());
            }

            properties.insert(params.name.clone(), JsonValue::Object(param_schema));

            if params.required {
                required.push(JsonValue::String(params.name.clone()));
            }
        }

        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required
            }
        })
    }
}

/// MCP资源类型
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceKind {
    /// 文本资源
    Text,
    /// 二进制资源
    Binary,
    /// JSON资源
    JSON,
}

impl ResourceKind {
    pub fn as_str(&self) -> &str {
        match self {
            ResourceKind::Text => "text",
            ResourceKind::Binary => "blob",
            ResourceKind::JSON => "json",
        }
    }
}

/// MCP资源
#[derive(Debug, Clone)]
pub struct McpResource {
    /// 资源URI
    pub uri: String,
    /// 资源名称
    pub name: String,
    /// 资源描述
    pub description: String,
    /// 资源类型
    pub kind: ResourceKind,
    /// MIME类型
    pub mime_type: Option<String>,
    /// 资源内容 (根据类型存储不同格式)
    pub content: Option<ResourceContent>,
}

/// 资源内容枚举
#[derive(Debug, Clone)]
pub enum ResourceContent {
    /// 文本内容
    Text(String),
    /// 二进制内容 (base64编码)
    Binary(Vec<u8>),
    /// JSON内容
    JSON(JsonValue),
}

impl McpResource {
    /// 创建新资源
    pub fn new(uri: String, name: String, description: String, kind: ResourceKind) -> Self {
        Self {
            uri,
            name,
            description,
            kind,
            mime_type: None,
            content: None,
        }
    }

    /// 设置MIME类型
    pub fn set_mime_type(mut self, mime_type: String) -> Self {
        self.mime_type = Some(mime_type);
        self
    }

    /// 设置文本内容
    pub fn set_text_content(mut self, content: String) -> Self {
        self.content = Some(ResourceContent::Text(content));
        self
    }

    /// 设置二进制内容
    pub fn set_binary_content(mut self, content: Vec<u8>) -> Self {
        self.content = Some(ResourceContent::Binary(content));
        self
    }

    /// 设置JSON内容
    pub fn set_json_content(mut self, content: JsonValue) -> Self {
        self.content = Some(ResourceContent::JSON(content));
        self
    }

    /// 读取资源内容
    pub fn read_content(&self) -> McpResult<&ResourceContent> {
        self.content
            .as_ref()
            .ok_or_else(|| McpError::ResourceError("资源没有设置内容".to_string()))
    }

    /// 读取文本内容
    pub fn read_text(&self) -> McpResult<&str> {
        match self.read_content()? {
            ResourceContent::Text(text) => Ok(text.as_str()),
            _ => Err(McpError::ResourceError("资源类型不是文本".to_string())),
        }
    }

    /// 读取二进制内容
    pub fn read_binary(&self) -> McpResult<&[u8]> {
        match self.read_content()? {
            ResourceContent::Binary(bytes) => Ok(bytes.as_slice()),
            _ => Err(McpError::ResourceError("资源类型不是二进制".to_string())),
        }
    }

    /// 读取JSON内容
    pub fn read_json(&self) -> McpResult<&JsonValue> {
        match self.read_content()? {
            ResourceContent::JSON(json) => Ok(json),
            _ => Err(McpError::ResourceError("资源类型不是JSON".to_string())),
        }
    }

    /// 转换为JSON格式
    pub fn to_json(&self) -> JsonValue {
        let mut obj = serde_json::Map::new();
        obj.insert("uri".to_string(), JsonValue::String(self.uri.clone()));
        obj.insert("name".to_string(), JsonValue::String(self.name.clone()));
        obj.insert(
            "description".to_string(),
            JsonValue::String(self.description.clone()),
        );
        obj.insert(
            "type".to_string(),
            JsonValue::String(self.kind.as_str().to_string()),
        );

        if let Some(ref mime) = self.mime_type {
            obj.insert("mimeType".to_string(), JsonValue::String(mime.clone()));
        }

        JsonValue::Object(obj)
    }
}

/// MCP提示参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptArg {
    /// 参数名称
    pub name: String,
    /// 参数描述
    pub description: String,
    /// 是否必需
    pub required: bool,
}

impl PromptArg {
    /// 创建新的提示参数
    pub fn new(name: String, description: String, required: bool) -> Self {
        Self {
            name,
            description,
            required,
        }
    }
}

/// MCP提示
#[derive(Debug, Clone)]
pub struct McpPrompt {
    /// 提示名称
    pub name: String,
    /// 提示描述
    pub description: String,
    /// 参数列表
    pub param_list: Vec<PromptArg>,
    /// 提示模板
    pub template: String,
}

impl McpPrompt {
    /// 创建新提示
    pub fn new(name: String, description: String, template: String) -> Self {
        Self {
            name,
            description,
            param_list: Vec::new(),
            template,
        }
    }

    /// 添加参数
    pub fn add_param(mut self, params: PromptArg) -> Self {
        self.param_list.push(params);
        self
    }

    /// 填充提示模板
    pub fn render(&self, params: &HashMap<String, String>) -> McpResult<String> {
        let mut result = self.template.clone();

        // 验证必需参数
        for PromptArg in &self.param_list {
            if PromptArg.required && !params.contains_key(&PromptArg.name) {
                return Err(McpError::PromptError(format!(
                    "缺少必需参数: {}",
                    PromptArg.name
                )));
            }
        }

        // 替换变量
        for (key, val) in params {
            let placeholder = format!("{{{}}}", key);
            result = result.replace(&placeholder, val);
        }

        Ok(result)
    }

    /// 转换为JSON格式
    pub fn to_json(&self) -> JsonValue {
        let arguments: Vec<JsonValue> = self
            .param_list
            .iter()
            .map(|p| {
                serde_json::json!({
                    "name": p.name,
                    "description": p.description,
                    "required": p.required
                })
            })
            .collect();

        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "arguments": arguments
        })
    }
}

/// MCP服务器配置
#[derive(Debug, Clone)]
pub struct McpServerConfig {
    /// 服务器名称
    pub name: String,
    /// 服务器版本
    pub version: String,
    /// 服务器描述
    pub description: Option<String>,
    /// 协议版本
    pub protocol_version: String,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            name: "Qi MCP Server".to_string(),
            version: "0.1.0".to_string(),
            description: None,
            protocol_version: "2025-06-18".to_string(),
        }
    }
}

/// MCP服务器
#[derive(Debug)]
pub struct McpServer {
    /// 服务器配置
    config: McpServerConfig,
    /// 注册的工具（IndexMap：迭代序 = 注册序，tools/list 输出跨运行确定）
    tool_map: IndexMap<String, McpTool>,
    /// 注册的资源（同上，resources/list 按注册序）
    resource_map: IndexMap<String, McpResource>,
    /// 注册的提示（同上，prompts/list 按注册序）
    prompt_map: IndexMap<String, McpPrompt>,
    /// 是否正在运行
    running: bool,
    /// 当前日志级别（logging/setLevel 设置）
    pub log_level: String,
}

impl McpServer {
    /// 创建新的MCP服务器
    pub fn new(config: McpServerConfig) -> Self {
        Self {
            config,
            tool_map: IndexMap::new(),
            resource_map: IndexMap::new(),
            prompt_map: IndexMap::new(),
            running: false,
            log_level: "info".to_string(),
        }
    }

    /// 注册工具
    pub fn register_tool(&mut self, tool: McpTool) -> McpResult<()> {
        if self.tool_map.contains_key(&tool.name) {
            return Err(McpError::ToolError(format!("工具已存在: {}", tool.name)));
        }
        self.tool_map.insert(tool.name.clone(), tool);
        Ok(())
    }

    /// 注册资源
    pub fn register_resource(&mut self, resource: McpResource) -> McpResult<()> {
        if self.resource_map.contains_key(&resource.uri) {
            return Err(McpError::ResourceError(format!(
                "资源已存在: {}",
                resource.uri
            )));
        }
        self.resource_map.insert(resource.uri.clone(), resource);
        Ok(())
    }

    /// 注册提示
    pub fn register_prompt(&mut self, prompt: McpPrompt) -> McpResult<()> {
        if self.prompt_map.contains_key(&prompt.name) {
            return Err(McpError::PromptError(format!(
                "提示已存在: {}",
                prompt.name
            )));
        }
        self.prompt_map.insert(prompt.name.clone(), prompt);
        Ok(())
    }

    /// 获取工具列表
    pub fn list_tools(&self) -> Vec<JsonValue> {
        self.tool_map
            .values()
            .map(|tool| tool.to_schema())
            .collect()
    }

    /// 获取资源列表
    pub fn list_resources(&self) -> Vec<JsonValue> {
        self.resource_map
            .values()
            .map(|resource| resource.to_json())
            .collect()
    }

    /// 获取提示列表
    pub fn list_prompts(&self) -> Vec<JsonValue> {
        self.prompt_map
            .values()
            .map(|prompt| prompt.to_json())
            .collect()
    }

    /// 执行工具
    pub fn call_tool(
        &self,
        tool_name: &str,
        params: &HashMap<String, JsonValue>,
    ) -> McpResult<JsonValue> {
        let tool = self
            .tool_map
            .get(tool_name)
            .ok_or_else(|| McpError::ToolError(format!("工具不存在: {}", tool_name)))?;

        tool.execute(params)
    }

    /// 获取资源
    pub fn get_resource(&self, uri: &str) -> McpResult<&McpResource> {
        self.resource_map
            .get(uri)
            .ok_or_else(|| McpError::ResourceError(format!("资源不存在: {}", uri)))
    }

    /// 获取提示
    pub fn get_prompt(&self, name: &str) -> McpResult<&McpPrompt> {
        self.prompt_map
            .get(name)
            .ok_or_else(|| McpError::PromptError(format!("提示不存在: {}", name)))
    }

    /// 为工具添加参数
    pub fn add_tool_param(&mut self, tool_name: &str, params: ToolParam) -> McpResult<()> {
        let tool = self
            .tool_map
            .get_mut(tool_name)
            .ok_or_else(|| McpError::ToolError(format!("工具不存在: {}", tool_name)))?;

        tool.param_list.push(params);
        Ok(())
    }

    /// 设置工具回调ID
    pub fn set_tool_callback_id(&mut self, tool_name: &str, callback_id: String) -> McpResult<()> {
        let tool = self
            .tool_map
            .get_mut(tool_name)
            .ok_or_else(|| McpError::ToolError(format!("工具不存在: {}", tool_name)))?;

        tool.callback_id = Some(callback_id);
        Ok(())
    }

    /// 设置工具回调闭包对象指针 (Qi 闭包对象地址)
    pub fn set_tool_callback_ptr(&mut self, tool_name: &str, ptr: usize) -> McpResult<()> {
        let tool = self
            .tool_map
            .get_mut(tool_name)
            .ok_or_else(|| McpError::ToolError(format!("工具不存在: {}", tool_name)))?;

        tool.callback_ptr = Some(ptr);
        Ok(())
    }

    /// 设置工具原始 inputSchema (完整 JSON Schema 字符串)
    pub fn set_tool_raw_schema(&mut self, tool_name: &str, schema: JsonValue) -> McpResult<()> {
        let tool = self
            .tool_map
            .get_mut(tool_name)
            .ok_or_else(|| McpError::ToolError(format!("工具不存在: {}", tool_name)))?;

        tool.raw_input_schema = Some(schema);
        Ok(())
    }

    /// 获取工具
    pub fn get_tool(&self, tool_name: &str) -> McpResult<&McpTool> {
        self.tool_map
            .get(tool_name)
            .ok_or_else(|| McpError::ToolError(format!("工具不存在: {}", tool_name)))
    }

    /// 获取工具（可变）
    pub fn get_tool_mut(&mut self, tool_name: &str) -> McpResult<&mut McpTool> {
        self.tool_map
            .get_mut(tool_name)
            .ok_or_else(|| McpError::ToolError(format!("工具不存在: {}", tool_name)))
    }

    /// 设置资源内容（文本）
    pub fn set_resource_text(&mut self, uri: &str, content: String) -> McpResult<()> {
        let resource = self
            .resource_map
            .get_mut(uri)
            .ok_or_else(|| McpError::ResourceError(format!("资源不存在: {}", uri)))?;

        resource.content = Some(ResourceContent::Text(content));
        Ok(())
    }

    /// 设置资源内容（二进制）
    pub fn set_resource_binary(&mut self, uri: &str, content: Vec<u8>) -> McpResult<()> {
        let resource = self
            .resource_map
            .get_mut(uri)
            .ok_or_else(|| McpError::ResourceError(format!("资源不存在: {}", uri)))?;

        resource.content = Some(ResourceContent::Binary(content));
        Ok(())
    }

    /// 设置资源内容（JSON）
    pub fn set_resource_json(&mut self, uri: &str, content: JsonValue) -> McpResult<()> {
        let resource = self
            .resource_map
            .get_mut(uri)
            .ok_or_else(|| McpError::ResourceError(format!("资源不存在: {}", uri)))?;

        resource.content = Some(ResourceContent::JSON(content));
        Ok(())
    }

    /// 读取资源内容（文本）
    pub fn read_resource_text(&self, uri: &str) -> McpResult<&str> {
        let resource = self.get_resource(uri)?;
        resource.read_text()
    }

    /// 读取资源内容（二进制）
    pub fn read_resource_binary(&self, uri: &str) -> McpResult<&[u8]> {
        let resource = self.get_resource(uri)?;
        resource.read_binary()
    }

    /// 读取资源内容（JSON）
    pub fn read_resource_json(&self, uri: &str) -> McpResult<&JsonValue> {
        let resource = self.get_resource(uri)?;
        resource.read_json()
    }

    /// 启动服务器
    pub fn start(&mut self) -> McpResult<()> {
        if self.running {
            return Err(McpError::ServerError("服务器已在运行".to_string()));
        }
        self.running = true;
        Ok(())
    }

    /// 停止服务器
    pub fn stop(&mut self) -> McpResult<()> {
        if !self.running {
            return Err(McpError::ServerError("服务器未运行".to_string()));
        }
        self.running = false;
        Ok(())
    }

    /// 获取服务器信息
    pub fn server_info(&self) -> JsonValue {
        serde_json::json!({
            "name": self.config.name,
            "version": self.config.version,
            "protocolVersion": self.config.protocol_version,
            "description": self.config.description,
            "capabilities": {
                "tools": !self.tool_map.is_empty(),
                "resources": !self.resource_map.is_empty(),
                "prompts": !self.prompt_map.is_empty()
            }
        })
    }

    /// 检查是否正在运行
    pub fn is_running(&self) -> bool {
        self.running
    }
}

/// MCP服务器模块
#[derive(Debug)]
pub struct McpServerModule {
    /// 默认配置
    default_cfg: McpServerConfig,
}

impl McpServerModule {
    /// 创建新的MCP服务器模块
    pub fn new() -> Self {
        Self {
            default_cfg: McpServerConfig::default(),
        }
    }

    /// 创建MCP服务器
    pub fn create_server(&self, config: Option<McpServerConfig>) -> McpServer {
        let config = config.unwrap_or_else(|| self.default_cfg.clone());
        McpServer::new(config)
    }

    /// 创建工具
    pub fn create_tool(&self, name: String, description: String) -> McpTool {
        McpTool::new(name, description)
    }

    /// 创建资源
    pub fn create_resource(
        &self,
        uri: String,
        name: String,
        description: String,
        kind: ResourceKind,
    ) -> McpResource {
        McpResource::new(uri, name, description, kind)
    }

    /// 创建提示
    pub fn create_prompt(&self, name: String, description: String, template: String) -> McpPrompt {
        McpPrompt::new(name, description, template)
    }
}

impl Default for McpServerModule {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_tool() {
        let params = ToolParam::new(
            "输入".to_string(),
            "string".to_string(),
            "输入文本".to_string(),
            true,
        );

        let tool = McpTool::new("测试工具".to_string(), "测试描述".to_string()).add_param(params);

        assert_eq!(tool.name, "测试工具");
        assert_eq!(tool.param_list.len(), 1);
    }

    #[test]
    fn test_tool_schema() {
        let params = ToolParam::new(
            "文本".to_string(),
            "string".to_string(),
            "输入文本".to_string(),
            true,
        );

        let tool = McpTool::new("echo".to_string(), "回显工具".to_string()).add_param(params);

        let schema = tool.to_schema();
        assert!(schema["name"].as_str().unwrap() == "echo");
        assert!(schema["inputSchema"]["required"].as_array().unwrap().len() == 1);
    }

    #[test]
    fn test_create_resource() {
        let resource = McpResource::new(
            "file:///test.txt".to_string(),
            "测试文件".to_string(),
            "测试资源".to_string(),
            ResourceKind::Text,
        );

        assert_eq!(resource.uri, "file:///test.txt");
        assert_eq!(resource.kind, ResourceKind::Text);
    }

    #[test]
    fn test_create_prompt() {
        let params = PromptArg::new("主题".to_string(), "文章主题".to_string(), true);

        let prompt = McpPrompt::new(
            "写作助手".to_string(),
            "帮助写作".to_string(),
            "请写一篇关于{主题}的文章".to_string(),
        )
        .add_param(params);

        let mut param_map = HashMap::new();
        param_map.insert("主题".to_string(), "AI".to_string());

        let result = prompt.render(&param_map).unwrap();
        assert!(result.contains("AI"));
    }

    #[test]
    fn test_mcp_server() {
        let module = McpServerModule::new();
        let mut server = module.create_server(None);

        let tool = module.create_tool("测试".to_string(), "测试工具".to_string());
        server.register_tool(tool).unwrap();

        let tools = server.list_tools();
        assert_eq!(tools.len(), 1);

        assert!(!server.is_running());
        server.start().unwrap();
        assert!(server.is_running());
        server.stop().unwrap();
        assert!(!server.is_running());
    }

    #[test]
    fn test_server_info() {
        let module = McpServerModule::new();
        let server = module.create_server(None);

        let info = server.server_info();
        assert_eq!(info["name"].as_str().unwrap(), "Qi MCP Server");
        assert_eq!(info["protocolVersion"].as_str().unwrap(), "2025-06-18");
    }
}
