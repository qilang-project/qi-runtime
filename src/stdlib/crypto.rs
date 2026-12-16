//! 加密模块
//!
//! 本模块提供加密功能，包括哈希、编码和消息认证码操作。

use super::{StdlibError, StdlibResult, StdlibValue};
use md5::Md5;
use sha2::{Digest, Sha256, Sha512};

/// 摘要转小写十六进制。digest 0.11 的输出数组（hybrid_array::Array）不再实现
/// LowerHex，`format!("{:x}", 结果)` 编不过，逐字节拼。
fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut str_val = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(str_val, "{:02x}", b);
    }
    str_val
}

/// 加密操作类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum CryptoOp {
    /// MD5 哈希
    Md5Hash,
    /// SHA256 哈希
    Sha256Hash,
    /// SHA512 哈希
    Sha512Hash,
    /// Base64 编码
    Base64Encode,
    /// Base64 解码
    Base64Decode,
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
    pub fn set_encoding(&mut self, fmt_kind: EncodingFormat) {
        self.encoding_format = fmt_kind;
    }

    /// 执行加密操作
    pub fn execute_op(&self, op: CryptoOp, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        match op {
            CryptoOp::Md5Hash => self.md5_hash(params),
            CryptoOp::Sha256Hash => self.sha256_hash(params),
            CryptoOp::Sha512Hash => self.sha512_hash(params),
            CryptoOp::Base64Encode => self.base64_encode(params),
            CryptoOp::Base64Decode => self.base64_decode(params),
            CryptoOp::HMAC_SHA256 => self.hmac_sha256(params),
            CryptoOp::HMAC_SHA512 => self.hmac_sha512(params),
        }
    }

    /// 计算 MD5 哈希
    fn md5_hash(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "md5哈希".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let input = match &params[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "md5哈希".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let mut hasher = Md5::new();
        hasher.update(input);
        let result = hasher.finalize();

        let hash_val = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&result),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, result)
            }
        };

        Ok(StdlibValue::String(hash_val))
    }

    /// 计算 SHA256 哈希
    fn sha256_hash(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "sha256哈希".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let input = match &params[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "sha256哈希".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let mut hasher = Sha256::new();
        hasher.update(input);
        let result = hasher.finalize();

        let hash_val = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&result),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, result)
            }
        };

        Ok(StdlibValue::String(hash_val))
    }

    /// 计算 SHA512 哈希
    fn sha512_hash(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "sha512哈希".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let input = match &params[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "sha512哈希".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let mut hasher = Sha512::new();
        hasher.update(input);
        let result = hasher.finalize();

        let hash_val = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&result),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, result)
            }
        };

        Ok(StdlibValue::String(hash_val))
    }

    /// Base64 编码
    fn base64_encode(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "base64编码".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let input = match &params[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "base64编码".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, input);
        Ok(StdlibValue::String(encoded))
    }

    /// Base64 解码
    fn base64_decode(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.is_empty() {
            return Err(StdlibError::CryptoError {
                operation: "base64解码".to_string(),
                message: "需要字符串参数".to_string(),
            });
        }

        let input = match &params[0] {
            StdlibValue::String(s) => s,
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "base64解码".to_string(),
                    message: "参数必须是字符串".to_string(),
                });
            }
        };

        let decoded_bytes =
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, input).map_err(
                |e| StdlibError::CryptoError {
                    operation: "base64解码".to_string(),
                    message: format!("Base64解码失败: {}", e),
                },
            )?;

        let result = String::from_utf8(decoded_bytes).map_err(|e| StdlibError::CryptoError {
            operation: "base64解码".to_string(),
            message: format!("UTF-8转换失败: {}", e),
        })?;

        Ok(StdlibValue::String(result))
    }

    /// 计算 HMAC-SHA256 消息认证码
    fn hmac_sha256(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() < 2 {
            return Err(StdlibError::CryptoError {
                operation: "hmac_sha256".to_string(),
                message: "需要消息和密钥两个参数".to_string(),
            });
        }

        let msg = match &params[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "hmac_sha256".to_string(),
                    message: "第一个参数（消息）必须是字符串".to_string(),
                });
            }
        };

        let secret_key = match &params[1] {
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

        let mut mac =
            HmacSha256::new_from_slice(secret_key).map_err(|e| StdlibError::CryptoError {
                operation: "hmac_sha256".to_string(),
                message: format!("HMAC初始化失败: {}", e),
            })?;

        mac.update(msg);
        let result = mac.finalize();
        let auth_bytes = result.into_bytes();

        let hash_val = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&auth_bytes),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, auth_bytes)
            }
        };

        Ok(StdlibValue::String(hash_val))
    }

    /// 计算 HMAC-SHA512 消息认证码
    fn hmac_sha512(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() < 2 {
            return Err(StdlibError::CryptoError {
                operation: "hmac_sha512".to_string(),
                message: "需要消息和密钥两个参数".to_string(),
            });
        }

        let msg = match &params[0] {
            StdlibValue::String(s) => s.as_bytes(),
            _ => {
                return Err(StdlibError::CryptoError {
                    operation: "hmac_sha512".to_string(),
                    message: "第一个参数（消息）必须是字符串".to_string(),
                });
            }
        };

        let secret_key = match &params[1] {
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

        let mut mac =
            HmacSha512::new_from_slice(secret_key).map_err(|e| StdlibError::CryptoError {
                operation: "hmac_sha512".to_string(),
                message: format!("HMAC初始化失败: {}", e),
            })?;

        mac.update(msg);
        let result = mac.finalize();
        let auth_bytes = result.into_bytes();

        let hash_val = match self.encoding_format {
            EncodingFormat::Hex => to_hex(&auth_bytes),
            EncodingFormat::Base64 => {
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, auth_bytes)
            }
        };

        Ok(StdlibValue::String(hash_val))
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
        let crypto = CryptoModule::new();
        let params = vec![StdlibValue::String("hello".to_string())];
        let result = crypto.md5_hash(&params).unwrap();

        match result {
            StdlibValue::String(hash_val) => {
                assert_eq!(hash_val, "5d41402abc4b2a76b9719d911017c592");
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_sha256_hash() {
        let crypto = CryptoModule::new();
        let params = vec![StdlibValue::String("hello".to_string())];
        let result = crypto.sha256_hash(&params).unwrap();

        match result {
            StdlibValue::String(hash_val) => {
                assert_eq!(
                    hash_val,
                    "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
                );
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_sha512_hash() {
        let crypto = CryptoModule::new();
        let params = vec![StdlibValue::String("hello".to_string())];
        let result = crypto.sha512_hash(&params).unwrap();

        match result {
            StdlibValue::String(hash_val) => {
                assert!(hash_val.starts_with("9b71d224bd62f3785d96d46ad3ea3d73"));
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_base64_roundtrip() {
        let crypto = CryptoModule::new();

        // 测试编码
        let params = vec![StdlibValue::String("hello world".to_string())];
        let encoded = crypto.base64_encode(&params).unwrap();

        match encoded {
            StdlibValue::String(s) => {
                assert_eq!(s, "aGVsbG8gd29ybGQ=");

                // 测试解码
                let decode_params = vec![StdlibValue::String(s)];
                let decode_result = crypto.base64_decode(&decode_params).unwrap();

                match decode_result {
                    StdlibValue::String(orig_text) => {
                        assert_eq!(orig_text, "hello world");
                    }
                    _ => panic!("期望字符串结果"),
                }
            }
            _ => panic!("期望字符串结果"),
        }
    }

    #[test]
    fn test_hmac_sha256() {
        let crypto = CryptoModule::new();
        let params = vec![
            StdlibValue::String("message".to_string()),
            StdlibValue::String("secret-key".to_string()),
        ];
        let result = crypto.hmac_sha256(&params).unwrap();

        match result {
            StdlibValue::String(hash_val) => {
                // 验证是否为有效的十六进制字符串（SHA256 = 64个十六进制字符）
                assert_eq!(hash_val.len(), 64);
                assert!(hash_val.chars().all(|c| c.is_ascii_hexdigit()));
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
        let crypto = CryptoModule::new();
        let params = vec![StdlibValue::String("你好世界".to_string())];
        let result = crypto.sha256_hash(&params).unwrap();

        match result {
            StdlibValue::String(hash_val) => {
                // 验证中文文本的哈希计算正确
                assert_eq!(hash_val.len(), 64);
                assert!(hash_val.chars().all(|c| c.is_ascii_hexdigit()));
            }
            _ => panic!("期望字符串结果"),
        }
    }
}
