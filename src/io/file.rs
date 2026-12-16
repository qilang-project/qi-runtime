//! 文件操作模块
//!
//! 提供文件读写、创建、删除等操作

use crate::stdlib::{StdlibError, StdlibResult, StdlibValue};
use std::fs;
use std::path::Path;

/// IO 操作错误
#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error("文件不存在: {0}")]
    FileNotFound(String),

    #[error("权限拒绝: {0}")]
    PermissionDenied(String),

    #[error("文件已存在: {0}")]
    FileAlreadyExists(String),

    #[error("无效路径: {0}")]
    InvalidPath(String),

    #[error("读取错误: {0}")]
    ReadError(String),

    #[error("写入错误: {0}")]
    WriteError(String),

    #[error("IO 错误: {0}")]
    GenericError(String),
}

impl From<IoError> for StdlibError {
    fn from(err: IoError) -> Self {
        StdlibError::InvalidParameter {
            parameter: "io_operation".to_string(),
            message: err.to_string(),
        }
    }
}

impl From<std::io::Error> for IoError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => IoError::FileNotFound(err.to_string()),
            std::io::ErrorKind::PermissionDenied => IoError::PermissionDenied(err.to_string()),
            std::io::ErrorKind::AlreadyExists => IoError::FileAlreadyExists(err.to_string()),
            _ => IoError::GenericError(err.to_string()),
        }
    }
}

/// 文件操作枚举
#[derive(Debug, Clone, PartialEq)]
pub enum FileOp {
    /// 读取文件全部内容
    Read,
    /// 写入内容到文件（覆盖）
    Write,
    /// 追加内容到文件
    Append,
    /// 删除文件
    Delete,
    /// 创建文件
    Create,
    /// 检查文件是否存在
    Exists,
    /// 获取文件大小
    Size,
    /// 创建目录
    CreateDir,
    /// 删除目录
    RemoveDir,
    /// 列出目录内容
    ListDir,
}

/// 文件模块
pub struct FileModule;

impl FileModule {
    /// 创建新的文件模块实例
    pub fn new() -> Self {
        Self
    }

    /// 执行文件操作
    pub fn execute_op(&self, op: FileOp, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        match op {
            FileOp::Read => self.read_file(params),
            FileOp::Write => self.write_file(params),
            FileOp::Append => self.append_file(params),
            FileOp::Delete => self.delete_file(params),
            FileOp::Create => self.create_file(params),
            FileOp::Exists => self.file_exists(params),
            FileOp::Size => self.file_size(params),
            FileOp::CreateDir => self.create_dir(params),
            FileOp::RemoveDir => self.remove_dir(params),
            FileOp::ListDir => self.list_dir(params),
        }
    }

    /// 读取文件全部内容
    fn read_file(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 1 {
            return Err(IoError::GenericError("读取文件需要1个参数：文件路径".to_string()).into());
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("文件路径必须是字符串".to_string()))?;

        let content = fs::read_to_string(&path).map_err(IoError::from)?;

        Ok(StdlibValue::String(content))
    }

    /// 写入内容到文件（覆盖）
    fn write_file(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 2 {
            return Err(
                IoError::GenericError("写入文件需要2个参数：文件路径、内容".to_string()).into(),
            );
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("文件路径必须是字符串".to_string()))?;

        let content = params[1]
            .as_string()
            .ok_or_else(|| IoError::WriteError("写入内容必须是字符串".to_string()))?;

        fs::write(&path, content).map_err(IoError::from)?;

        Ok(StdlibValue::Boolean(true))
    }

    /// 追加内容到文件
    fn append_file(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 2 {
            return Err(
                IoError::GenericError("追加文件需要2个参数：文件路径、内容".to_string()).into(),
            );
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("文件路径必须是字符串".to_string()))?;

        let content = params[1]
            .as_string()
            .ok_or_else(|| IoError::WriteError("追加内容必须是字符串".to_string()))?;

        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(IoError::from)?;

        file.write_all(content.as_bytes())
            .map_err(|e| IoError::WriteError(e.to_string()))?;

        Ok(StdlibValue::Boolean(true))
    }

    /// 删除文件
    fn delete_file(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 1 {
            return Err(IoError::GenericError("删除文件需要1个参数：文件路径".to_string()).into());
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("文件路径必须是字符串".to_string()))?;

        fs::remove_file(&path).map_err(IoError::from)?;

        Ok(StdlibValue::Boolean(true))
    }

    /// 创建空文件
    fn create_file(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 1 {
            return Err(IoError::GenericError("创建文件需要1个参数：文件路径".to_string()).into());
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("文件路径必须是字符串".to_string()))?;

        fs::File::create(&path).map_err(IoError::from)?;

        Ok(StdlibValue::Boolean(true))
    }

    /// 检查文件是否存在
    fn file_exists(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 1 {
            return Err(
                IoError::GenericError("检查文件存在需要1个参数：文件路径".to_string()).into(),
            );
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("文件路径必须是字符串".to_string()))?;

        let exists = Path::new(&path).exists();
        Ok(StdlibValue::Boolean(exists))
    }

    /// 获取文件大小
    fn file_size(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 1 {
            return Err(
                IoError::GenericError("获取文件大小需要1个参数：文件路径".to_string()).into(),
            );
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("文件路径必须是字符串".to_string()))?;

        let metadata = fs::metadata(&path).map_err(IoError::from)?;

        Ok(StdlibValue::Integer(metadata.len() as i64))
    }

    /// 创建目录
    fn create_dir(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 1 {
            return Err(IoError::GenericError("创建目录需要1个参数：目录路径".to_string()).into());
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("目录路径必须是字符串".to_string()))?;

        fs::create_dir_all(&path).map_err(IoError::from)?;

        Ok(StdlibValue::Boolean(true))
    }

    /// 删除目录
    fn remove_dir(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 1 {
            return Err(IoError::GenericError("删除目录需要1个参数：目录路径".to_string()).into());
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("目录路径必须是字符串".to_string()))?;

        fs::remove_dir_all(&path).map_err(IoError::from)?;

        Ok(StdlibValue::Boolean(true))
    }

    /// 列出目录内容
    fn list_dir(&self, params: &[StdlibValue]) -> StdlibResult<StdlibValue> {
        if params.len() != 1 {
            return Err(IoError::GenericError("列出目录需要1个参数：目录路径".to_string()).into());
        }

        let path = params[0]
            .as_string()
            .ok_or_else(|| IoError::InvalidPath("目录路径必须是字符串".to_string()))?;

        let entry_item: Vec<StdlibValue> = fs::read_dir(&path)
            .map_err(IoError::from)?
            .filter_map(|entry| entry.ok())
            .map(|entry| StdlibValue::String(entry.file_name().to_string_lossy().to_string()))
            .collect();

        Ok(StdlibValue::Array(entry_item))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_file_write_read() {
        let module = FileModule::new();
        let test_file_path = std::env::temp_dir().join("test_qi_io.txt");
        let test_file = test_file_path.to_str().unwrap();

        // 写入文件
        let write_params = vec![
            StdlibValue::String(test_file.to_string()),
            StdlibValue::String("测试内容".to_string()),
        ];
        let result = module.execute_op(FileOp::Write, &write_params);
        assert!(result.is_ok());

        // 读取文件
        let read_params = vec![StdlibValue::String(test_file.to_string())];
        let result = module.execute_op(FileOp::Read, &read_params);
        assert!(result.is_ok());
        if let Ok(StdlibValue::String(content)) = result {
            assert_eq!(content, "测试内容");
        }

        // 清理
        let _ = fs::remove_file(test_file);
    }

    #[test]
    fn test_file_exists() {
        let module = FileModule::new();
        let test_file_path = std::env::temp_dir().join("test_qi_exists.txt");
        let test_file = test_file_path.to_str().unwrap();

        // 文件不存在
        let params = vec![StdlibValue::String(test_file.to_string())];
        let result = module.execute_op(FileOp::Exists, &params);
        assert!(matches!(result, Ok(StdlibValue::Boolean(false))));

        // 创建文件
        fs::write(test_file, "test").unwrap();

        // 文件存在
        let result = module.execute_op(FileOp::Exists, &params);
        assert!(matches!(result, Ok(StdlibValue::Boolean(true))));

        // 清理
        let _ = fs::remove_file(test_file);
    }

    #[test]
    fn test_file_size() {
        let module = FileModule::new();
        let test_file_path = std::env::temp_dir().join("test_qi_size.txt");
        let test_file = test_file_path.to_str().unwrap();

        // 创建文件
        fs::write(test_file, "12345").unwrap();

        // 获取大小
        let params = vec![StdlibValue::String(test_file.to_string())];
        let result = module.execute_op(FileOp::Size, &params);
        assert!(matches!(result, Ok(StdlibValue::Integer(5))));

        // 清理
        let _ = fs::remove_file(test_file);
    }
}
