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
    服务器错误(String),

    #[error("工具错误: {0}")]
    工具错误(String),

    #[error("资源错误: {0}")]
    资源错误(String),

    #[error("提示错误: {0}")]
    提示错误(String),

    #[error("协议错误: {0}")]
    协议错误(String),

    #[error("JSON错误: {0}")]
    JSON错误(String),

    #[error("传输错误: {0}")]
    传输错误(String),

    #[error("无效参数: {0}")]
    无效参数(String),
}

pub type McpResult<T> = Result<T, McpError>;

/// 工具参数定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolParam {
    /// 参数名称
    pub 名称: String,
    /// 参数类型 (string, number, boolean, object, array)
    pub 类型: String,
    /// 参数描述
    pub 描述: String,
    /// 是否必需
    pub 必需: bool,
    /// 默认值
    pub 默认值: Option<JsonValue>,
}

impl ToolParam {
    /// 创建新的工具参数
    pub fn new(名称: String, 类型: String, 描述: String, 必需: bool) -> Self {
        Self {
            名称,
            类型,
            描述,
            必需,
            默认值: None,
        }
    }

    /// 设置默认值
    pub fn set_default_value(mut self, 默认值: JsonValue) -> Self {
        self.默认值 = Some(默认值);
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
    pub 名称: String,
    /// 工具描述
    pub 描述: String,
    /// 参数列表
    pub 参数列表: Vec<ToolParam>,
    /// 工具实现函数 (参数 -> 结果)
    pub 执行函数: Option<fn(&HashMap<String, JsonValue>) -> McpResult<JsonValue>>,
    /// 工具回调ID (用于从Qi语言层设置回调, 旧字符串方式)
    pub 回调ID: Option<String>,
    /// 工具回调闭包对象指针 (Qi 闭包对象地址, 用于stdio服务器直接调用)
    /// 对象布局: [fn_ptr_at_offset_0, env_slots...]
    /// 调用: trampoline(env=obj_ptr, args_json) → result_str
    pub 回调指针: Option<usize>,
    /// 原始 inputSchema 覆盖 (Qi 层直接给出完整 JSON Schema 字符串时使用)。
    /// 存在时 转为Schema 直接采用它, 不再从 参数列表 重建。
    pub 原始输入schema: Option<JsonValue>,
}

impl std::fmt::Debug for McpTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MCP工具")
            .field("名称", &self.名称)
            .field("描述", &self.描述)
            .field("参数列表", &self.参数列表)
            .field("执行函数", &self.执行函数.is_some())
            .field("回调ID", &self.回调ID)
            .field("回调指针", &self.回调指针)
            .field("原始输入schema", &self.原始输入schema.is_some())
            .finish()
    }
}

impl McpTool {
    /// 创建新工具
    pub fn new(名称: String, 描述: String) -> Self {
        Self {
            名称,
            描述,
            参数列表: Vec::new(),
            执行函数: None,
            回调ID: None,
            回调指针: None,
            原始输入schema: None,
        }
    }

    /// 设置回调ID
    pub fn set_callback_id(mut self, 回调ID: String) -> Self {
        self.回调ID = Some(回调ID);
        self
    }

    /// 设置回调闭包对象指针 (Qi 闭包对象地址)
    pub fn set_callback_ptr(mut self, 指针: usize) -> Self {
        self.回调指针 = Some(指针);
        self
    }

    /// 添加参数
    pub fn add_param(mut self, 参数: ToolParam) -> Self {
        self.参数列表.push(参数);
        self
    }

    /// 设置执行函数
    pub fn set_handler(
        mut self,
        函数: fn(&HashMap<String, JsonValue>) -> McpResult<JsonValue>,
    ) -> Self {
        self.执行函数 = Some(函数);
        self
    }

    /// 执行工具
    pub fn execute(&self, 参数: &HashMap<String, JsonValue>) -> McpResult<JsonValue> {
        // 验证必需参数
        for ToolParam in &self.参数列表 {
            if ToolParam.必需 && !参数.contains_key(&ToolParam.名称) {
                return Err(McpError::工具错误(format!(
                    "缺少必需参数: {}",
                    ToolParam.名称
                )));
            }
        }

        // 执行函数
        match self.执行函数 {
            Some(函数) => 函数(参数),
            None => Err(McpError::工具错误("工具未实现执行函数".to_string())),
        }
    }

    /// 转换为JSON Schema格式
    pub fn to_schema(&self) -> JsonValue {
        // 若 Qi 层已给出完整 inputSchema 字符串, 直接采用它。
        if let Some(schema) = &self.原始输入schema {
            return serde_json::json!({
                "name": self.名称,
                "description": self.描述,
                "inputSchema": schema
            });
        }

        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();

        for 参数 in &self.参数列表 {
            let mut param_schema = serde_json::Map::new();
            param_schema.insert("type".to_string(), JsonValue::String(参数.类型.clone()));
            param_schema.insert(
                "description".to_string(),
                JsonValue::String(参数.描述.clone()),
            );

            if let Some(ref 默认值) = 参数.默认值 {
                param_schema.insert("default".to_string(), 默认值.clone());
            }

            properties.insert(参数.名称.clone(), JsonValue::Object(param_schema));

            if 参数.必需 {
                required.push(JsonValue::String(参数.名称.clone()));
            }
        }

        serde_json::json!({
            "name": self.名称,
            "description": self.描述,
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
    文本,
    /// 二进制资源
    二进制,
    /// JSON资源
    JSON,
}

impl ResourceKind {
    pub fn as_str(&self) -> &str {
        match self {
            ResourceKind::文本 => "text",
            ResourceKind::二进制 => "blob",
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
    pub 名称: String,
    /// 资源描述
    pub 描述: String,
    /// 资源类型
    pub 类型: ResourceKind,
    /// MIME类型
    pub mime类型: Option<String>,
    /// 资源内容 (根据类型存储不同格式)
    pub 内容: Option<ResourceContent>,
}

/// 资源内容枚举
#[derive(Debug, Clone)]
pub enum ResourceContent {
    /// 文本内容
    文本(String),
    /// 二进制内容 (base64编码)
    二进制(Vec<u8>),
    /// JSON内容
    JSON(JsonValue),
}

impl McpResource {
    /// 创建新资源
    pub fn new(uri: String, 名称: String, 描述: String, 类型: ResourceKind) -> Self {
        Self {
            uri,
            名称,
            描述,
            类型,
            mime类型: None,
            内容: None,
        }
    }

    /// 设置MIME类型
    pub fn set_mime_type(mut self, mime类型: String) -> Self {
        self.mime类型 = Some(mime类型);
        self
    }

    /// 设置文本内容
    pub fn set_text_content(mut self, 内容: String) -> Self {
        self.内容 = Some(ResourceContent::文本(内容));
        self
    }

    /// 设置二进制内容
    pub fn set_binary_content(mut self, 内容: Vec<u8>) -> Self {
        self.内容 = Some(ResourceContent::二进制(内容));
        self
    }

    /// 设置JSON内容
    pub fn set_json_content(mut self, 内容: JsonValue) -> Self {
        self.内容 = Some(ResourceContent::JSON(内容));
        self
    }

    /// 读取资源内容
    pub fn read_content(&self) -> McpResult<&ResourceContent> {
        self.内容
            .as_ref()
            .ok_or_else(|| McpError::资源错误("资源没有设置内容".to_string()))
    }

    /// 读取文本内容
    pub fn read_text(&self) -> McpResult<&str> {
        match self.read_content()? {
            ResourceContent::文本(text) => Ok(text.as_str()),
            _ => Err(McpError::资源错误("资源类型不是文本".to_string())),
        }
    }

    /// 读取二进制内容
    pub fn read_binary(&self) -> McpResult<&[u8]> {
        match self.read_content()? {
            ResourceContent::二进制(bytes) => Ok(bytes.as_slice()),
            _ => Err(McpError::资源错误("资源类型不是二进制".to_string())),
        }
    }

    /// 读取JSON内容
    pub fn read_json(&self) -> McpResult<&JsonValue> {
        match self.read_content()? {
            ResourceContent::JSON(json) => Ok(json),
            _ => Err(McpError::资源错误("资源类型不是JSON".to_string())),
        }
    }

    /// 转换为JSON格式
    pub fn to_json(&self) -> JsonValue {
        let mut obj = serde_json::Map::new();
        obj.insert("uri".to_string(), JsonValue::String(self.uri.clone()));
        obj.insert("name".to_string(), JsonValue::String(self.名称.clone()));
        obj.insert(
            "description".to_string(),
            JsonValue::String(self.描述.clone()),
        );
        obj.insert(
            "type".to_string(),
            JsonValue::String(self.类型.as_str().to_string()),
        );

        if let Some(ref mime) = self.mime类型 {
            obj.insert("mimeType".to_string(), JsonValue::String(mime.clone()));
        }

        JsonValue::Object(obj)
    }
}

/// MCP提示参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptArg {
    /// 参数名称
    pub 名称: String,
    /// 参数描述
    pub 描述: String,
    /// 是否必需
    pub 必需: bool,
}

impl PromptArg {
    /// 创建新的提示参数
    pub fn new(名称: String, 描述: String, 必需: bool) -> Self {
        Self {
            名称, 描述, 必需
        }
    }
}

/// MCP提示
#[derive(Debug, Clone)]
pub struct McpPrompt {
    /// 提示名称
    pub 名称: String,
    /// 提示描述
    pub 描述: String,
    /// 参数列表
    pub 参数列表: Vec<PromptArg>,
    /// 提示模板
    pub 模板: String,
}

impl McpPrompt {
    /// 创建新提示
    pub fn new(名称: String, 描述: String, 模板: String) -> Self {
        Self {
            名称,
            描述,
            参数列表: Vec::new(),
            模板,
        }
    }

    /// 添加参数
    pub fn add_param(mut self, 参数: PromptArg) -> Self {
        self.参数列表.push(参数);
        self
    }

    /// 填充提示模板
    pub fn render(&self, 参数: &HashMap<String, String>) -> McpResult<String> {
        let mut 结果 = self.模板.clone();

        // 验证必需参数
        for PromptArg in &self.参数列表 {
            if PromptArg.必需 && !参数.contains_key(&PromptArg.名称) {
                return Err(McpError::提示错误(format!(
                    "缺少必需参数: {}",
                    PromptArg.名称
                )));
            }
        }

        // 替换变量
        for (键, 值) in 参数 {
            let 占位符 = format!("{{{}}}", 键);
            结果 = 结果.replace(&占位符, 值);
        }

        Ok(结果)
    }

    /// 转换为JSON格式
    pub fn to_json(&self) -> JsonValue {
        let arguments: Vec<JsonValue> = self
            .参数列表
            .iter()
            .map(|p| {
                serde_json::json!({
                    "name": p.名称,
                    "description": p.描述,
                    "required": p.必需
                })
            })
            .collect();

        serde_json::json!({
            "name": self.名称,
            "description": self.描述,
            "arguments": arguments
        })
    }
}

/// MCP服务器配置
#[derive(Debug, Clone)]
pub struct McpServerConfig {
    /// 服务器名称
    pub 名称: String,
    /// 服务器版本
    pub 版本: String,
    /// 服务器描述
    pub 描述: Option<String>,
    /// 协议版本
    pub 协议版本: String,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            名称: "Qi MCP Server".to_string(),
            版本: "0.1.0".to_string(),
            描述: None,
            协议版本: "2025-06-18".to_string(),
        }
    }
}

/// MCP服务器
#[derive(Debug)]
pub struct McpServer {
    /// 服务器配置
    配置: McpServerConfig,
    /// 注册的工具（IndexMap：迭代序 = 注册序，tools/list 输出跨运行确定）
    工具表: IndexMap<String, McpTool>,
    /// 注册的资源（同上，resources/list 按注册序）
    资源表: IndexMap<String, McpResource>,
    /// 注册的提示（同上，prompts/list 按注册序）
    提示表: IndexMap<String, McpPrompt>,
    /// 是否正在运行
    运行中: bool,
    /// 当前日志级别（logging/setLevel 设置）
    pub 日志级别: String,
}

impl McpServer {
    /// 创建新的MCP服务器
    pub fn new(配置: McpServerConfig) -> Self {
        Self {
            配置,
            工具表: IndexMap::new(),
            资源表: IndexMap::new(),
            提示表: IndexMap::new(),
            运行中: false,
            日志级别: "info".to_string(),
        }
    }

    /// 注册工具
    pub fn register_tool(&mut self, 工具: McpTool) -> McpResult<()> {
        if self.工具表.contains_key(&工具.名称) {
            return Err(McpError::工具错误(format!("工具已存在: {}", 工具.名称)));
        }
        self.工具表.insert(工具.名称.clone(), 工具);
        Ok(())
    }

    /// 注册资源
    pub fn register_resource(&mut self, 资源: McpResource) -> McpResult<()> {
        if self.资源表.contains_key(&资源.uri) {
            return Err(McpError::资源错误(format!("资源已存在: {}", 资源.uri)));
        }
        self.资源表.insert(资源.uri.clone(), 资源);
        Ok(())
    }

    /// 注册提示
    pub fn register_prompt(&mut self, 提示: McpPrompt) -> McpResult<()> {
        if self.提示表.contains_key(&提示.名称) {
            return Err(McpError::提示错误(format!("提示已存在: {}", 提示.名称)));
        }
        self.提示表.insert(提示.名称.clone(), 提示);
        Ok(())
    }

    /// 获取工具列表
    pub fn list_tools(&self) -> Vec<JsonValue> {
        self.工具表.values().map(|工具| 工具.to_schema()).collect()
    }

    /// 获取资源列表
    pub fn list_resources(&self) -> Vec<JsonValue> {
        self.资源表.values().map(|资源| 资源.to_json()).collect()
    }

    /// 获取提示列表
    pub fn list_prompts(&self) -> Vec<JsonValue> {
        self.提示表.values().map(|提示| 提示.to_json()).collect()
    }

    /// 执行工具
    pub fn call_tool(
        &self,
        工具名: &str,
        参数: &HashMap<String, JsonValue>,
    ) -> McpResult<JsonValue> {
        let 工具 = self
            .工具表
            .get(工具名)
            .ok_or_else(|| McpError::工具错误(format!("工具不存在: {}", 工具名)))?;

        工具.execute(参数)
    }

    /// 获取资源
    pub fn get_resource(&self, uri: &str) -> McpResult<&McpResource> {
        self.资源表
            .get(uri)
            .ok_or_else(|| McpError::资源错误(format!("资源不存在: {}", uri)))
    }

    /// 获取提示
    pub fn get_prompt(&self, 名称: &str) -> McpResult<&McpPrompt> {
        self.提示表
            .get(名称)
            .ok_or_else(|| McpError::提示错误(format!("提示不存在: {}", 名称)))
    }

    /// 为工具添加参数
    pub fn add_tool_param(&mut self, 工具名: &str, 参数: ToolParam) -> McpResult<()> {
        let 工具 = self
            .工具表
            .get_mut(工具名)
            .ok_or_else(|| McpError::工具错误(format!("工具不存在: {}", 工具名)))?;

        工具.参数列表.push(参数);
        Ok(())
    }

    /// 设置工具回调ID
    pub fn set_tool_callback_id(&mut self, 工具名: &str, 回调ID: String) -> McpResult<()> {
        let 工具 = self
            .工具表
            .get_mut(工具名)
            .ok_or_else(|| McpError::工具错误(format!("工具不存在: {}", 工具名)))?;

        工具.回调ID = Some(回调ID);
        Ok(())
    }

    /// 设置工具回调闭包对象指针 (Qi 闭包对象地址)
    pub fn set_tool_callback_ptr(&mut self, 工具名: &str, 指针: usize) -> McpResult<()> {
        let 工具 = self
            .工具表
            .get_mut(工具名)
            .ok_or_else(|| McpError::工具错误(format!("工具不存在: {}", 工具名)))?;

        工具.回调指针 = Some(指针);
        Ok(())
    }

    /// 设置工具原始 inputSchema (完整 JSON Schema 字符串)
    pub fn set_tool_raw_schema(&mut self, 工具名: &str, schema: JsonValue) -> McpResult<()> {
        let 工具 = self
            .工具表
            .get_mut(工具名)
            .ok_or_else(|| McpError::工具错误(format!("工具不存在: {}", 工具名)))?;

        工具.原始输入schema = Some(schema);
        Ok(())
    }

    /// 获取工具
    pub fn get_tool(&self, 工具名: &str) -> McpResult<&McpTool> {
        self.工具表
            .get(工具名)
            .ok_or_else(|| McpError::工具错误(format!("工具不存在: {}", 工具名)))
    }

    /// 获取工具（可变）
    pub fn get_tool_mut(&mut self, 工具名: &str) -> McpResult<&mut McpTool> {
        self.工具表
            .get_mut(工具名)
            .ok_or_else(|| McpError::工具错误(format!("工具不存在: {}", 工具名)))
    }

    /// 设置资源内容（文本）
    pub fn set_resource_text(&mut self, uri: &str, 内容: String) -> McpResult<()> {
        let 资源 = self
            .资源表
            .get_mut(uri)
            .ok_or_else(|| McpError::资源错误(format!("资源不存在: {}", uri)))?;

        资源.内容 = Some(ResourceContent::文本(内容));
        Ok(())
    }

    /// 设置资源内容（二进制）
    pub fn set_resource_binary(&mut self, uri: &str, 内容: Vec<u8>) -> McpResult<()> {
        let 资源 = self
            .资源表
            .get_mut(uri)
            .ok_or_else(|| McpError::资源错误(format!("资源不存在: {}", uri)))?;

        资源.内容 = Some(ResourceContent::二进制(内容));
        Ok(())
    }

    /// 设置资源内容（JSON）
    pub fn set_resource_json(&mut self, uri: &str, 内容: JsonValue) -> McpResult<()> {
        let 资源 = self
            .资源表
            .get_mut(uri)
            .ok_or_else(|| McpError::资源错误(format!("资源不存在: {}", uri)))?;

        资源.内容 = Some(ResourceContent::JSON(内容));
        Ok(())
    }

    /// 读取资源内容（文本）
    pub fn read_resource_text(&self, uri: &str) -> McpResult<&str> {
        let 资源 = self.get_resource(uri)?;
        资源.read_text()
    }

    /// 读取资源内容（二进制）
    pub fn read_resource_binary(&self, uri: &str) -> McpResult<&[u8]> {
        let 资源 = self.get_resource(uri)?;
        资源.read_binary()
    }

    /// 读取资源内容（JSON）
    pub fn read_resource_json(&self, uri: &str) -> McpResult<&JsonValue> {
        let 资源 = self.get_resource(uri)?;
        资源.read_json()
    }

    /// 启动服务器
    pub fn start(&mut self) -> McpResult<()> {
        if self.运行中 {
            return Err(McpError::服务器错误("服务器已在运行".to_string()));
        }
        self.运行中 = true;
        Ok(())
    }

    /// 停止服务器
    pub fn stop(&mut self) -> McpResult<()> {
        if !self.运行中 {
            return Err(McpError::服务器错误("服务器未运行".to_string()));
        }
        self.运行中 = false;
        Ok(())
    }

    /// 获取服务器信息
    pub fn server_info(&self) -> JsonValue {
        serde_json::json!({
            "name": self.配置.名称,
            "version": self.配置.版本,
            "protocolVersion": self.配置.协议版本,
            "description": self.配置.描述,
            "capabilities": {
                "tools": !self.工具表.is_empty(),
                "resources": !self.资源表.is_empty(),
                "prompts": !self.提示表.is_empty()
            }
        })
    }

    /// 检查是否正在运行
    pub fn is_running(&self) -> bool {
        self.运行中
    }
}

/// MCP服务器模块
#[derive(Debug)]
pub struct McpServerModule {
    /// 默认配置
    默认配置: McpServerConfig,
}

impl McpServerModule {
    /// 创建新的MCP服务器模块
    pub fn new() -> Self {
        Self {
            默认配置: McpServerConfig::default(),
        }
    }

    /// 创建MCP服务器
    pub fn create_server(&self, 配置: Option<McpServerConfig>) -> McpServer {
        let 配置 = 配置.unwrap_or_else(|| self.默认配置.clone());
        McpServer::new(配置)
    }

    /// 创建工具
    pub fn create_tool(&self, 名称: String, 描述: String) -> McpTool {
        McpTool::new(名称, 描述)
    }

    /// 创建资源
    pub fn create_resource(
        &self,
        uri: String,
        名称: String,
        描述: String,
        类型: ResourceKind,
    ) -> McpResource {
        McpResource::new(uri, 名称, 描述, 类型)
    }

    /// 创建提示
    pub fn create_prompt(&self, 名称: String, 描述: String, 模板: String) -> McpPrompt {
        McpPrompt::new(名称, 描述, 模板)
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
        let 参数 = ToolParam::new(
            "输入".to_string(),
            "string".to_string(),
            "输入文本".to_string(),
            true,
        );

        let 工具 = McpTool::new("测试工具".to_string(), "测试描述".to_string()).add_param(参数);

        assert_eq!(工具.名称, "测试工具");
        assert_eq!(工具.参数列表.len(), 1);
    }

    #[test]
    fn test_tool_schema() {
        let 参数 = ToolParam::new(
            "文本".to_string(),
            "string".to_string(),
            "输入文本".to_string(),
            true,
        );

        let 工具 = McpTool::new("echo".to_string(), "回显工具".to_string()).add_param(参数);

        let schema = 工具.to_schema();
        assert!(schema["name"].as_str().unwrap() == "echo");
        assert!(schema["inputSchema"]["required"].as_array().unwrap().len() == 1);
    }

    #[test]
    fn test_create_resource() {
        let 资源 = McpResource::new(
            "file:///test.txt".to_string(),
            "测试文件".to_string(),
            "测试资源".to_string(),
            ResourceKind::文本,
        );

        assert_eq!(资源.uri, "file:///test.txt");
        assert_eq!(资源.类型, ResourceKind::文本);
    }

    #[test]
    fn test_create_prompt() {
        let 参数 = PromptArg::new("主题".to_string(), "文章主题".to_string(), true);

        let 提示 = McpPrompt::new(
            "写作助手".to_string(),
            "帮助写作".to_string(),
            "请写一篇关于{主题}的文章".to_string(),
        )
        .add_param(参数);

        let mut 参数map = HashMap::new();
        参数map.insert("主题".to_string(), "AI".to_string());

        let 结果 = 提示.render(&参数map).unwrap();
        assert!(结果.contains("AI"));
    }

    #[test]
    fn test_mcp_server() {
        let 模块 = McpServerModule::new();
        let mut 服务器 = 模块.create_server(None);

        let 工具 = 模块.create_tool("测试".to_string(), "测试工具".to_string());
        服务器.register_tool(工具).unwrap();

        let 工具列表 = 服务器.list_tools();
        assert_eq!(工具列表.len(), 1);

        assert!(!服务器.is_running());
        服务器.start().unwrap();
        assert!(服务器.is_running());
        服务器.stop().unwrap();
        assert!(!服务器.is_running());
    }

    #[test]
    fn test_server_info() {
        let 模块 = McpServerModule::new();
        let 服务器 = 模块.create_server(None);

        let 信息 = 服务器.server_info();
        assert_eq!(信息["name"].as_str().unwrap(), "Qi MCP Server");
        assert_eq!(信息["protocolVersion"].as_str().unwrap(), "2025-06-18");
    }
}
