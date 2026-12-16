//! 向量数学模块 (Vector Mathematics Module)
//!
//! 提供向量化数学计算功能,支持中文接口
//! Provides vectorized mathematical operations with Chinese interface

use std::collections::HashMap;

/// 向量运算错误
#[derive(Debug, thiserror::Error)]
pub enum VectorError {
    #[error("维度不匹配")]
    DimensionMismatch,

    #[error("零向量错误: {0}")]
    ZeroVector(String),

    #[error("索引越界: {0}")]
    IndexOutOfBounds(String),

    #[error("无效操作: {0}")]
    InvalidOperation(String),

    #[error("数值错误: {0}")]
    NumericError(String),
}

pub type VectorResult<T> = Result<T, VectorError>;

/// 向量 (Vector) - 数学向量类型
#[derive(Debug, Clone, PartialEq)]
pub struct Vector {
    /// 向量元素
    pub 元素: Vec<f64>,
}

impl Vector {
    /// 创建新向量
    pub fn new(元素: Vec<f64>) -> Self {
        Self { 元素 }
    }

    /// 从数组创建
    pub fn from_slice(arr: &[f64]) -> Self {
        Self {
            元素: arr.to_vec()
        }
    }

    /// 零向量
    pub fn zeros(维度: usize) -> Self {
        Self {
            元素: vec![0.0; 维度],
        }
    }

    /// 单位向量
    pub fn unit(维度: usize, 位置: usize) -> VectorResult<Self> {
        if 位置 >= 维度 {
            return Err(VectorError::InvalidOperation("位置超出维度".to_string()));
        }
        let mut 元素 = vec![0.0; 维度];
        元素[位置] = 1.0;
        Ok(Self { 元素 })
    }

    /// 获取维度
    pub fn dim(&self) -> usize {
        self.元素.len()
    }

    /// 获取长度(模)
    pub fn norm(&self) -> f64 {
        self.元素.iter().map(|x| x * x).sum::<f64>().sqrt()
    }

    /// 归一化
    pub fn normalize(&self) -> VectorResult<Self> {
        let 长度 = self.norm();
        if 长度 == 0.0 {
            return Err(VectorError::InvalidOperation(
                "零向量无法归一化".to_string(),
            ));
        }
        Ok(Self {
            元素: self.元素.iter().map(|x| x / 长度).collect(),
        })
    }

    /// 向量加法
    pub fn add(&self, 其他: &Vector) -> VectorResult<Self> {
        if self.dim() != 其他.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        Ok(Self {
            元素: self
                .元素
                .iter()
                .zip(其他.元素.iter())
                .map(|(a, b)| a + b)
                .collect(),
        })
    }

    /// 向量减法
    pub fn sub(&self, 其他: &Vector) -> VectorResult<Self> {
        if self.dim() != 其他.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        Ok(Self {
            元素: self
                .元素
                .iter()
                .zip(其他.元素.iter())
                .map(|(a, b)| a - b)
                .collect(),
        })
    }

    /// 数量乘法
    pub fn scale(&self, 标量: f64) -> Self {
        Self {
            元素: self.元素.iter().map(|x| x * 标量).collect(),
        }
    }

    /// 点积
    pub fn dot(&self, 其他: &Vector) -> VectorResult<f64> {
        if self.dim() != 其他.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        Ok(self
            .元素
            .iter()
            .zip(其他.元素.iter())
            .map(|(a, b)| a * b)
            .sum())
    }

    /// 叉积 (仅适用于3维向量)
    pub fn cross(&self, 其他: &Vector) -> VectorResult<Self> {
        if self.dim() != 3 || 其他.dim() != 3 {
            return Err(VectorError::InvalidOperation(
                "叉积仅支持3维向量".to_string(),
            ));
        }
        let a = &self.元素;
        let b = &其他.元素;
        Ok(Self {
            元素: vec![
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ],
        })
    }

    /// 元素级乘法 (Hadamard积)
    pub fn elem_mul(&self, 其他: &Vector) -> VectorResult<Self> {
        if self.dim() != 其他.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        Ok(Self {
            元素: self
                .元素
                .iter()
                .zip(其他.元素.iter())
                .map(|(a, b)| a * b)
                .collect(),
        })
    }

    /// 元素级除法
    pub fn elem_div(&self, 其他: &Vector) -> VectorResult<Self> {
        if self.dim() != 其他.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        for &值 in &其他.元素 {
            if 值 == 0.0 {
                return Err(VectorError::InvalidOperation("除数不能为零".to_string()));
            }
        }
        Ok(Self {
            元素: self
                .元素
                .iter()
                .zip(其他.元素.iter())
                .map(|(a, b)| a / b)
                .collect(),
        })
    }

    /// 向量投影 (将self投影到other上)
    pub fn project(&self, 其他: &Vector) -> VectorResult<Self> {
        let dot = self.dot(其他)?;
        let 长度平方 = 其他.元素.iter().map(|x| x * x).sum::<f64>();
        if 长度平方 == 0.0 {
            return Err(VectorError::InvalidOperation(
                "无法投影到零向量".to_string(),
            ));
        }
        Ok(其他.scale(dot / 长度平方))
    }

    /// 距离
    pub fn distance(&self, 其他: &Vector) -> VectorResult<f64> {
        Ok(self.sub(其他)?.norm())
    }

    /// 夹角 (弧度)
    pub fn angle(&self, 其他: &Vector) -> VectorResult<f64> {
        let dot = self.dot(其他)?;
        let 长度积 = self.norm() * 其他.norm();
        if 长度积 == 0.0 {
            return Err(VectorError::InvalidOperation("零向量没有夹角".to_string()));
        }
        Ok((dot / 长度积).acos())
    }
}

/// 向量数学模块
#[derive(Debug)]
pub struct VectorModule {
    /// 缓存的常用向量
    常用向量: HashMap<String, Vector>,
}

impl VectorModule {
    /// 创建新模块
    pub fn new() -> Self {
        let mut 模块 = Self {
            常用向量: HashMap::new(),
        };
        模块.init_common_vectors();
        模块
    }

    /// 初始化常用向量
    fn init_common_vectors(&mut self) {
        // 2D基向量
        self.常用向量
            .insert("单位X".to_string(), Vector::from_slice(&[1.0, 0.0]));
        self.常用向量
            .insert("单位Y".to_string(), Vector::from_slice(&[0.0, 1.0]));

        // 3D基向量
        self.常用向量
            .insert("单位X3D".to_string(), Vector::from_slice(&[1.0, 0.0, 0.0]));
        self.常用向量
            .insert("单位Y3D".to_string(), Vector::from_slice(&[0.0, 1.0, 0.0]));
        self.常用向量
            .insert("单位Z3D".to_string(), Vector::from_slice(&[0.0, 0.0, 1.0]));
    }

    /// 获取常用向量
    pub fn get_common_vector(&self, 名称: &str) -> Option<&Vector> {
        self.常用向量.get(名称)
    }

    /// 向量化运算 - 对数组中每个元素应用函数
    pub fn vectorize(&self, 数据: &[f64], 函数: fn(f64) -> f64) -> Vec<f64> {
        数据.iter().map(|&x| 函数(x)).collect()
    }

    /// 向量化 - 平方根
    pub fn vec_sqrt(&self, 数据: &[f64]) -> VectorResult<Vec<f64>> {
        let mut 结果 = Vec::with_capacity(数据.len());
        for &值 in 数据 {
            if 值 < 0.0 {
                return Err(VectorError::InvalidOperation(
                    "负数没有实数平方根".to_string(),
                ));
            }
            结果.push(值.sqrt());
        }
        Ok(结果)
    }

    /// 向量化 - 正弦
    pub fn vec_sin(&self, 数据: &[f64]) -> Vec<f64> {
        数据.iter().map(|&x| x.sin()).collect()
    }

    /// 向量化 - 余弦
    pub fn vec_cos(&self, 数据: &[f64]) -> Vec<f64> {
        数据.iter().map(|&x| x.cos()).collect()
    }

    /// 向量化 - 指数
    pub fn vec_exp(&self, 数据: &[f64]) -> Vec<f64> {
        数据.iter().map(|&x| x.exp()).collect()
    }

    /// 向量化 - 自然对数
    pub fn vec_ln(&self, 数据: &[f64]) -> VectorResult<Vec<f64>> {
        let mut 结果 = Vec::with_capacity(数据.len());
        for &值 in 数据 {
            if 值 <= 0.0 {
                return Err(VectorError::InvalidOperation(
                    "对数函数的参数必须为正数".to_string(),
                ));
            }
            结果.push(值.ln());
        }
        Ok(结果)
    }

    /// 向量化 - 幂运算
    pub fn vec_pow(&self, 数据: &[f64], 指数: f64) -> Vec<f64> {
        数据.iter().map(|&x| x.powf(指数)).collect()
    }

    /// 向量化 - 绝对值
    pub fn vec_abs(&self, 数据: &[f64]) -> Vec<f64> {
        数据.iter().map(|&x| x.abs()).collect()
    }

    /// 聚合函数 - 求和
    pub fn sum(&self, 数据: &[f64]) -> f64 {
        数据.iter().sum()
    }

    /// 聚合函数 - 求积
    pub fn product(&self, 数据: &[f64]) -> f64 {
        数据.iter().product()
    }

    /// 聚合函数 - 平均值
    pub fn mean(&self, 数据: &[f64]) -> VectorResult<f64> {
        if 数据.is_empty() {
            return Err(VectorError::InvalidOperation(
                "空数组没有平均值".to_string(),
            ));
        }
        Ok(self.sum(数据) / 数据.len() as f64)
    }

    /// 聚合函数 - 最大值
    pub fn max_val(&self, 数据: &[f64]) -> VectorResult<f64> {
        数据
            .iter()
            .max_by(|a, b| a.partial_cmp(b).unwrap())
            .copied()
            .ok_or_else(|| VectorError::InvalidOperation("空数组没有最大值".to_string()))
    }

    /// 聚合函数 - 最小值
    pub fn min_val(&self, 数据: &[f64]) -> VectorResult<f64> {
        数据
            .iter()
            .min_by(|a, b| a.partial_cmp(b).unwrap())
            .copied()
            .ok_or_else(|| VectorError::InvalidOperation("空数组没有最小值".to_string()))
    }

    /// 统计函数 - 方差
    pub fn variance(&self, 数据: &[f64]) -> VectorResult<f64> {
        let 平均 = self.mean(数据)?;
        let 平方和 = 数据.iter().map(|x| (x - 平均).powi(2)).sum::<f64>();
        Ok(平方和 / 数据.len() as f64)
    }

    /// 统计函数 - 标准差
    pub fn std_dev(&self, 数据: &[f64]) -> VectorResult<f64> {
        Ok(self.variance(数据)?.sqrt())
    }
}

impl Default for VectorModule {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vector_create() {
        let v = Vector::from_slice(&[1.0, 2.0, 3.0]);
        assert_eq!(v.dim(), 3);
        assert_eq!(v.元素, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn test_vector_add() {
        let v1 = Vector::from_slice(&[1.0, 2.0]);
        let v2 = Vector::from_slice(&[3.0, 4.0]);
        let 结果 = v1.add(&v2).unwrap();
        assert_eq!(结果.元素, vec![4.0, 6.0]);
    }

    #[test]
    fn test_dot_product() {
        let v1 = Vector::from_slice(&[1.0, 2.0, 3.0]);
        let v2 = Vector::from_slice(&[4.0, 5.0, 6.0]);
        let 结果 = v1.dot(&v2).unwrap();
        assert_eq!(结果, 32.0); // 1*4 + 2*5 + 3*6 = 32
    }

    #[test]
    fn test_vectorized_ops() {
        let 模块 = VectorModule::new();
        let 数据 = vec![1.0, 4.0, 9.0, 16.0];
        let 结果 = 模块.vec_sqrt(&数据).unwrap();
        assert_eq!(结果, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn test_stats_fns() {
        let 模块 = VectorModule::new();
        let 数据 = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(模块.sum(&数据), 15.0);
        assert_eq!(模块.mean(&数据).unwrap(), 3.0);
        assert_eq!(模块.max_val(&数据).unwrap(), 5.0);
        assert_eq!(模块.min_val(&数据).unwrap(), 1.0);
    }
}
