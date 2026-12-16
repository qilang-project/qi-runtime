//! 加密模块
//!
//! 本模块提供加密功能，包括哈希、编码和消息认证码操作。

use super::{StdlibError, StdlibResult, StdlibValue};
use md5::Md5;
use sha2::{Digest, Sha256, Sha512};

/// 摘要转小写十六进制。digest 0.11 的输出数组（hybrid_array::Array）不再实现
/// LowerHex，`format!("{:x}", 结果)` 编不过，逐字节拼。
fn to_hex(字节: &[u8]) -> String {
    use std::fmt::Write;
    let mut 串 = String::with_capacity(字节.len() * 2);
    for b in 字节 {
        let _ = write!(串, "{:02x}", b);
    }
    串
}

/// 加密操作类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum CryptoOp {
    /// MD5 哈希
    MD5哈希,
    /// SHA256 哈希
    SHA256哈希,
    /// SHA512 哈希
    SHA512哈希,
    /// Base64 编码
    Base64编码,
    /// Base64 解码
    Base64解码,
    /// HMAC-SHA256 消息认证码
    HMAC_SHA256,
    /// HMAC-SHA512 消息认证码
    HMAC_SHA512,
}

/// 加密模块
#[derive(Debug)]
pub struct CryptoModule {
    /// 编码格式（十六进制或Base64）
    encoding_format: EncodingFormat,
}

/// 哈希输出的编码格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingFormat {
    /// 十六进制编码
    Hex,
    /// Base64 编码
    Base64,
}

impl CryptoModule {
    /// 创建新的加密模块
    pub fn new() -> Self {
        Self {
            encoding_format: EncodingFormat::Hex,
        }
    }

    /// 使用指定编码格式创建加密模块
    pub fn with_encoding(encoding_format: EncodingFormat) -> Self {
        Self { encoding_format }
    }

    /// 初始化加密模块
    pub fn init(&mut self) -> StdlibResult<()> {
        Ok(())
    }

    /// 设置编码格式
    pub fn set_encoding(&mut self, 格式: EncodingFormat) {
        self.encoding_format = 格式;
    }

    /// 执行加密操作
    pub fn execute_op(
        &self, 操作: CryptoOp, 参数: &[StdlibValue]
    ) -> StdlibResult<StdlibValue> {
        match 操作 {
            CryptoOp::MD5哈希 => self.md5_hash(参数),
            CryptoOp::SHA256哈希 => self.sha256_hash(参数),
            CryptoOp::SHA512哈希 => self.sha512_hash(参数),
            CryptoOp::Base64编码 => self.base64_encode(参数),
            CryptoOp::Base64解码 => self.base64_decode(参数),
            CryptoOp::HMAC_SHA256 => self.hmac_sha256(参数),
            CryptoOp::HMAC_SHA512 => self.hmac_sha512(参数),
        }
    }

    /// 计算 MD5 哈希
    fn md5_hash(&self, 参数: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if 参数.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "md5哈希".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let 输入 = match &参数[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "md5哈希".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let mut 哈希器 = Md5::new();
        哈希器.update(输入);
        let 结果 = 哈希器.finalize();

        let 哈希值 = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&结果),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, 结果)
            }
        };

        Ok(StdlibValue::String(哈希值))
    }

    /// 计算 SHA256 哈希
    fn sha256_hash(&self, 参数: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if 参数.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "sha256哈希".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let 输入 = match &参数[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "sha256哈希".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let mut 哈希器 = Sha256::new();
        哈希器.update(输入);
        let 结果 = 哈希器.finalize();

        let 哈希值 = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&结果),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, 结果)
            }
        };

        Ok(StdlibValue::String(哈希值))
    }

    /// 计算 SHA512 哈希
    fn sha512_hash(&self, 参数: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if 参数.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "sha512哈希".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let 输入 = match &参数[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "sha512哈希".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let mut 哈希器 = Sha512::new();
        哈希器.update(输入);
        let 结果 = 哈希器.finalize();

        let 哈希值 = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&结果),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, 结果)
            }
        };

        Ok(StdlibValue::String(哈希值))
    }

    /// Base64 编码
    fn base64_encode(&self, 参数: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if 参数.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "base64编码".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let 输入 = match &参数[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "base64编码".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let 编码结果 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, 输入);
        Ok(StdlibValue::String(编码结果))
    }

    /// Base64 解码
    fn base64_decode(&self, 参数: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if 参数.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "base64解码".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let 输入 = match &参数[0] {
            StdlibValue::String(s) => s,
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "base64解码".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let 解码字节 = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, 输入)
            .map_err(|e| StdlibError::CryptoError {
                operation: "base64解码".to_string(),
                message: format!("Base64解码失败: {}", e),
            })?;

        let 结果 = String::from_utf8(解码字节).map_err(|e| StdlibError::CryptoError {
            operation: "base64解码".to_string(),
            message: format!("UTF-8转换失败: {}", e),
        })?;

        Ok(StdlibValue::String(结果))
    }

    /// 计算 HMAC-SHA256 消息认证码
    fn hmac_sha256(&self, 参数: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if 参数.len() < 2 {
            return Err(StdlibError::CryptoError {
                operation: "hmac_sha256".to_string(),
                message: "需要消息和密钥两个参数".to_string(),
            });
        }

        let 消息 = match &参数[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "hmac_sha256".to_string(),
                    message: "第一个参数（消息）必须是字符串".to_string(),
                });
            }
        };

        let 密钥 = match &参数[1] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "hmac_sha256".to_string(),
                    message: "第二个参数（密钥）必须是字符串".to_string(),
                });
            }
        };

        use hmac::{Hmac, KeyInit, Mac};
        type HmacSha256 = Hmac<Sha256>;

        let mut mac = HmacSha256::new_from_slice(密钥).map_err(|e| StdlibError::CryptoError {
            operation: "hmac_sha256".to_string(),
            message: format!("HMAC初始化失败: {}", e),
        })?;

        mac.update(消息);
        let 结果 = mac.finalize();
        let 认证码字节 = 结果.into_bytes();

        let 哈希值 = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&认证码字节),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, 认证码字节)
            }
        };

        Ok(StdlibValue::String(哈希值))
    }

    /// 计算 HMAC-SHA512 消息认证码
    fn hmac_sha512(&self, 参数: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if 参数.len() < 2 {
            return Err(StdlibError::CryptoError {
                operation: "hmac_sha512".to_string(),
                message: "需要消息和密钥两个参数".to_string(),
            });
        }

        let 消息 = match &参数[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "hmac_sha512".to_string(),
                    message: "第一个参数（消息）必须是字符串".to_string(),
                });
            }
        };

        let 密钥 = match &参数[1] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "hmac_sha512".to_string(),
                    message: "第二个参数（密钥）必须是字符串".to_string(),
                });
            }
        };

        use hmac::{Hmac, KeyInit, Mac};
        type HmacSha512 = Hmac<Sha512>;

        let mut mac = HmacSha512::new_from_slice(密钥).map_err(|e| StdlibError::CryptoError {
            operation: "hmac_sha512".to_string(),
            message: format!("HMAC初始化失败: {}", e),
        })?;

        mac.update(消息);
        let 结果 = mac.finalize();
        let 认证码字节 = 结果.into_bytes();

        let 哈希值 = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&认证码字节),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, 认证码字节)
            }
        };

        Ok(StdlibValue::String(哈希值))
    }
}

impl Default for CryptoModule {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_md5_hash() {
        let 加密 = CryptoModule::new();
        let 参数 = vec![StdlibValue::String("hello".to_string())];
        let 结果 = 加密.md5_hash(&参数).unwrap();

        match 结果 {
            StdlibValue::String(哈希值) => {
                assert_eq!(哈希值, "5d41402abc4b2a76b9719d911017c592");
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_sha256_hash() {
        let 加密 = CryptoModule::new();
        let 参数 = vec![StdlibValue::String("hello".to_string())];
        let 结果 = 加密.sha256_hash(&参数).unwrap();

        match 结果 {
            StdlibValue::String(哈希值) => {
                assert_eq!(
                    哈希值,
                    "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
                );
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_sha512_hash() {
        let 加密 = CryptoModule::new();
        let 参数 = vec![StdlibValue::String("hello".to_string())];
        let 结果 = 加密.sha512_hash(&参数).unwrap();

        match 结果 {
            StdlibValue::String(哈希值) => {
                assert!(哈希值.starts_with("9b71d224bd62f3785d96d46ad3ea3d73"));
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_base64_roundtrip() {
        let 加密 = CryptoModule::new();

        // 测试编码
        let 参数 = vec![StdlibValue::String("hello world".to_string())];
        let 编码结果 = 加密.base64_encode(&参数).unwrap();

        match 编码结果 {
            StdlibValue::String(s) => {
                assert_eq!(s, "aGVsbG8gd29ybGQ=");

                // 测试解码
                let 解码参数 = vec![StdlibValue::String(s)];
                let 解码结果 = 加密.base64_decode(&解码参数).unwrap();

                match 解码结果 {
                    StdlibValue::String(原文) => {
                        assert_eq!(原文, "hello world");
                    }
                    _ => panic!("期望字符串结果"),
                }
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_hmac_sha256() {
        let 加密 = CryptoModule::new();
        let 参数 = vec![
            StdlibValue::String("message".to_string()),
            StdlibValue::String("secret-key".to_string()),
        ];
        let 结果 = 加密.hmac_sha256(&参数).unwrap();

        match 结果 {
            StdlibValue::String(哈希值) => {
                // 验证是否为有效的十六进制字符串（SHA256 = 64个十六进制字符）
                assert_eq!(哈希值.len(), 64);
                assert!(哈希值.chars().all(|c| c.is_ascii_hexdigit()));
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_crypto_module_create() {
        let crypto = CryptoModule::new();
        assert_eq!(crypto.encoding_format, EncodingFormat::Hex);

        let crypto_base64 = CryptoModule::with_encoding(EncodingFormat::Base64);
        assert_eq!(crypto_base64.encoding_format, EncodingFormat::Base64);
    }

    #[test]
    fn test_cjk_text_hash() {
        let 加密 = CryptoModule::new();
        let 参数 = vec![StdlibValue::String("你好世界".to_string())];
        let 结果 = 加密.sha256_hash(&参数).unwrap();

        match 结果 {
            StdlibValue::String(哈希值) => {
                // 验证中文文本的哈希计算正确
                assert_eq!(哈希值.len(), 64);
                assert!(哈希值.chars().all(|c| c.is_ascii_hexdigit()));
            }
            _ => panic!("期望字符串结果"),
        }
    }
}
