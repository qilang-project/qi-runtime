//! 大模型模块 (Large Language Model Module)
//!
//! 提供 LLM、RAG、向量化等 AI 功能的中文接口
//! Provides LLM, RAG, embedding and other AI capabilities with Chinese interface

#![allow(non_snake_case)]

use std::collections::HashMap;

/// 大模型错误
#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("嵌入错误: {0}")]
    EmbeddingError(String),

    #[error("知识库错误: {0}")]
    KnowledgeBaseError(String),

    #[error("模板错误: {0}")]
    TemplateError(String),

    #[error("生成错误: {0}")]
    GenerationError(String),

    #[error("代理错误: {0}")]
    AgentError(String),

    #[error("无效参数: {0}")]
    InvalidParam(String),

    #[error("网络错误: {0}")]
    NetworkError(String),
}

pub type LlmResult<T> = Result<T, LlmError>;

/// 向量 (用于嵌入)
pub type Vector = Vec<f64>;

/// 嵌入结果
#[derive(Debug, Clone)]
pub struct EmbedResult {
    /// 文本内容
    pub text: String,
    /// 向量表示
    pub Vector: Vector,
    /// 维度
    pub dim: usize,
}

impl EmbedResult {
    /// 创建新的嵌入结果
    pub fn new(text: String, Vector: Vector) -> Self {
        let dim = Vector.len();
        Self { text, Vector, dim }
    }

    /// 计算与另一个嵌入的余弦相似度
    pub fn similarity(&self, other: &EmbedResult) -> LlmResult<f64> {
        if self.dim != other.dim {
            return Err(LlmError::EmbeddingError("维度不匹配".to_string()));
        }

        let dot: f64 = self
            .Vector
            .iter()
            .zip(other.Vector.iter())
            .map(|(a, b)| a * b)
            .sum();

        let norm_a: f64 = self.Vector.iter().map(|x| x * x).sum::<f64>().sqrt();
        let norm_b: f64 = other.Vector.iter().map(|x| x * x).sum::<f64>().sqrt();

        if norm_a == 0.0 || norm_b == 0.0 {
            return Err(LlmError::EmbeddingError("零向量无法计算相似度".to_string()));
        }

        Ok(dot / (norm_a * norm_b))
    }
}

/// 嵌入器配置
#[derive(Debug, Clone)]
pub struct EmbedderConfig {
    /// 模型名称
    pub model: String,
    /// API 端点
    pub endpoint: Option<String>,
    /// 维度
    pub dim: usize,
}

impl Default for EmbedderConfig {
    fn default() -> Self {
        Self {
            model: "text-embedding-3-small".to_string(),
            endpoint: None,
            dim: 1536,
        }
    }
}

/// 嵌入器 (Embedding)
#[derive(Debug)]
pub struct Embedder {
    /// 配置
    config: EmbedderConfig,
}

impl Embedder {
    /// 创建新的嵌入器
    pub fn new(config: EmbedderConfig) -> Self {
        Self { config }
    }

    /// 对文本进行向量化
    pub fn embed(&self, text: &str) -> LlmResult<EmbedResult> {
        // TODO: 实际实现需要调用 LLM API
        // 这里返回模拟数据
        let Vector = vec![0.1; self.config.dim];
        Ok(EmbedResult::new(text.to_string(), Vector))
    }

    /// 批量嵌入
    pub fn embed_batch(&self, text_list: &[String]) -> LlmResult<Vec<EmbedResult>> {
        text_list.iter().map(|text| self.embed(text)).collect()
    }
}

/// 知识库文档
#[derive(Debug, Clone)]
pub struct Document {
    /// 文档ID
    pub id: String,
    /// 内容
    pub content: String,
    /// 嵌入向量
    pub embedding: Vector,
    /// 元数据
    pub metadata: HashMap<String, String>,
}

impl Document {
    /// 创建新文档
    pub fn new(id: String, content: String, embedding: Vector) -> Self {
        Self {
            id,
            content,
            embedding,
            metadata: HashMap::new(),
        }
    }

    /// 添加元数据
    pub fn add_metadata(mut self, key: String, val: String) -> Self {
        self.metadata.insert(key, val);
        self
    }
}

/// 检索结果
#[derive(Debug, Clone)]
pub struct SearchResult {
    /// 文档
    pub doc: Document,
    /// 相似度分数
    pub score: f64,
}

/// 向量存储/知识库 (Vector Store)
#[derive(Debug)]
pub struct KnowledgeBase {
    /// 存储的文档
    docs: Vec<Document>,
    /// 嵌入器
    Embedder: Embedder,
}

impl KnowledgeBase {
    /// 创建新的知识库
    pub fn new(Embedder: Embedder) -> Self {
        Self {
            docs: Vec::new(),
            Embedder,
        }
    }

    /// 添加文档
    pub fn add_document(
        &mut self,
        content: String,
        metadata: HashMap<String, String>,
    ) -> LlmResult<String> {
        let EmbedResult = self.Embedder.embed(&content)?;
        let id = format!("doc_{}", self.docs.len());

        let mut Document = Document::new(id.clone(), content, EmbedResult.Vector);
        for (key, val) in metadata {
            Document = Document.add_metadata(key, val);
        }

        self.docs.push(Document);
        Ok(id)
    }

    /// 检索相关文档
    pub fn search(&self, query: &str, count: usize) -> LlmResult<Vec<SearchResult>> {
        let query_embed = self.Embedder.embed(query)?;

        let mut result: Vec<SearchResult> = self
            .docs
            .iter()
            .map(|Document| {
                let score = self.compute_similarity(&query_embed.Vector, &Document.embedding);
                SearchResult {
                    doc: Document.clone(),
                    score,
                }
            })
            .collect();

        // 按分数降序排序
        result.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());

        // 返回前 N 个结果
        Ok(result.into_iter().take(count).collect())
    }

    /// 计算余弦相似度
    fn compute_similarity(&self, vec_a: &[f64], vec_b: &[f64]) -> f64 {
        if vec_a.len() != vec_b.len() {
            return 0.0;
        }

        let dot: f64 = vec_a.iter().zip(vec_b.iter()).map(|(a, b)| a * b).sum();
        let norm_a: f64 = vec_a.iter().map(|x| x * x).sum::<f64>().sqrt();
        let norm_b: f64 = vec_b.iter().map(|x| x * x).sum::<f64>().sqrt();

        if norm_a == 0.0 || norm_b == 0.0 {
            return 0.0;
        }

        dot / (norm_a * norm_b)
    }

    /// 获取文档数量
    pub fn doc_count(&self) -> usize {
        self.docs.len()
    }
}

/// 提示模板
#[derive(Debug, Clone)]
pub struct PromptTemplate {
    /// 模板内容
    template: String,
    /// 变量列表
    var: Vec<String>,
}

impl PromptTemplate {
    /// 创建新的提示模板
    pub fn new(template: String) -> Self {
        let var = Self::extract_vars(&template);
        Self { template, var }
    }

    /// 提取模板中的变量 (格式: {变量名})
    fn extract_vars(template: &str) -> Vec<String> {
        let mut var = Vec::new();
        let mut in_var = false;
        let mut curr_var = String::new();

        for ch in template.chars() {
            match ch {
                '{' => {
                    in_var = true;
                    curr_var.clear();
                }
                '}' => {
                    if in_var && !curr_var.is_empty() {
                        var.push(curr_var.clone());
                    }
                    in_var = false;
                }
                _ => {
                    if in_var {
                        curr_var.push(ch);
                    }
                }
            }
        }

        var
    }

    /// 填充模板
    pub fn fill(&self, params: &HashMap<String, String>) -> LlmResult<String> {
        let mut result = self.template.clone();

        for var_name in &self.var {
            if let Some(val) = params.get(var_name) {
                let placeholder = format!("{{{}}}", var_name);
                result = result.replace(&placeholder, val);
            } else {
                return Err(LlmError::TemplateError(format!("缺少变量: {}", var_name)));
            }
        }

        Ok(result)
    }

    /// 获取所有变量名
    pub fn get_vars(&self) -> &[String] {
        &self.var
    }
}

/// LLM 配置
#[derive(Debug, Clone)]
pub struct ModelConfig {
    /// 模型名称
    pub model: String,
    /// 温度参数
    pub temperature: f64,
    /// 最大token数
    pub MAX_LEN: usize,
    /// API端点
    pub endpoint: Option<String>,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            model: "gpt-3.5-turbo".to_string(),
            temperature: 0.7,
            MAX_LEN: 2048,
            endpoint: None,
        }
    }
}

/// 生成结果
#[derive(Debug, Clone)]
pub struct GenResult {
    /// 生成的文本
    pub text: String,
    /// 使用的token数
    pub token_count: usize,
}

// 这里原本有 检索增强生成(RAG) 和 智能代理(Agent) 两个结构体，`生成()` 恒返回
// "基于上下文回答: {问题}"、`运行()` 恒返回 "代理 X 完成任务: Y" —— 全是桩，
// 而且没有任何 FFI 把它们暴露给 qi 代码，纯粹是等着谁接上去的雷。
// 真正的 RAG / 代理在 qi-harness（用 qi 写的），检索用 vindex_ffi，
// 模型调用用 llm_ffi。这两个桩已删。

/// 大模型模块
#[derive(Debug)]
pub struct LlmModule {
    /// 默认嵌入器配置
    EmbedderConfig: EmbedderConfig,
}

impl LlmModule {
    /// 创建新的大模型模块
    pub fn new() -> Self {
        Self {
            EmbedderConfig: EmbedderConfig::default(),
        }
    }

    /// 创建嵌入器
    pub fn create_embedder(&self) -> Embedder {
        Embedder::new(self.EmbedderConfig.clone())
    }

    /// 创建知识库
    pub fn create_knowledge_base(&self) -> KnowledgeBase {
        let Embedder = self.create_embedder();
        KnowledgeBase::new(Embedder)
    }

    /// 创建提示模板
    pub fn create_template(&self, tmpl_content: String) -> PromptTemplate {
        PromptTemplate::new(tmpl_content)
    }
}

impl Default for LlmModule {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_embedder() {
        let config = EmbedderConfig::default();
        let Embedder = Embedder::new(config);

        let result = Embedder.embed("测试文本").unwrap();
        assert_eq!(result.text, "测试文本");
        assert_eq!(result.dim, 1536);
    }

    #[test]
    fn test_knowledge_base() {
        let module = LlmModule::new();
        let mut KnowledgeBase = module.create_knowledge_base();

        let mut metadata = HashMap::new();
        metadata.insert("来源".to_string(), "测试".to_string());

        KnowledgeBase
            .add_document("这是第一个文档".to_string(), metadata.clone())
            .unwrap();
        KnowledgeBase
            .add_document("这是第二个文档".to_string(), metadata)
            .unwrap();

        assert_eq!(KnowledgeBase.doc_count(), 2);

        let result = KnowledgeBase.search("测试查询", 1).unwrap();
        assert_eq!(result.len(), 1);
    }

    #[test]
    fn test_prompt_template() {
        let template = PromptTemplate::new("问题: {问题}\n上下文: {上下文}".to_string());

        let var = template.get_vars();
        assert_eq!(var.len(), 2);
        assert!(var.contains(&"问题".to_string()));
        assert!(var.contains(&"上下文".to_string()));

        let mut params = HashMap::new();
        params.insert("问题".to_string(), "什么是AI?".to_string());
        params.insert("上下文".to_string(), "AI是人工智能".to_string());

        let result = template.fill(&params).unwrap();
        assert!(result.contains("什么是AI?"));
        assert!(result.contains("AI是人工智能"));
    }

    // 测试RAG / 测试智能代理 两个用例随桩一起删了：它们断言的是
    // "基于上下文回答: X" 和 "代理 X 完成任务" 这两句假答案，
    // 桩没了就没有被测对象了。真实现的测试在 qi-harness。
}
