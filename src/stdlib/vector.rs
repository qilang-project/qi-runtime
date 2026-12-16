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
    pub elem: Vec<f64>,
}

impl Vector {
    /// 创建新向量
    pub fn new(elem: Vec<f64>) -> Self {
        Self { elem }
    }

    /// 从数组创建
    pub fn from_slice(arr: &[f64]) -> Self {
        Self { elem: arr.to_vec() }
    }

    /// 零向量
    pub fn zeros(dim: usize) -> Self {
        Self {
            elem: vec![0.0; dim],
        }
    }

    /// 单位向量
    pub fn unit(dim: usize, pos: usize) -> VectorResult<Self> {
        if pos >= dim {
            return Err(VectorError::InvalidOperation("位置超出维度".to_string()));
        }
        let mut elem = vec![0.0; dim];
        elem[pos] = 1.0;
        Ok(Self { elem })
    }

    /// 获取维度
    pub fn dim(&self) -> usize {
        self.elem.len()
    }

    /// 获取长度(模)
    pub fn norm(&self) -> f64 {
        self.elem.iter().map(|x| x * x).sum::<f64>().sqrt()
    }

    /// 归一化
    pub fn normalize(&self) -> VectorResult<Self> {
        let len_val = self.norm();
        if len_val == 0.0 {
            return Err(VectorError::InvalidOperation(
                "零向量无法归一化".to_string(),
            ));
        }
        Ok(Self {
            elem: self.elem.iter().map(|x| x / len_val).collect(),
        })
    }

    /// 向量加法
    pub fn add(&self, other: &Vector) -> VectorResult<Self> {
        if self.dim() != other.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        Ok(Self {
            elem: self
                .elem
                .iter()
                .zip(other.elem.iter())
                .map(|(a, b)| a + b)
                .collect(),
        })
    }

    /// 向量减法
    pub fn sub(&self, other: &Vector) -> VectorResult<Self> {
        if self.dim() != other.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        Ok(Self {
            elem: self
                .elem
                .iter()
                .zip(other.elem.iter())
                .map(|(a, b)| a - b)
                .collect(),
        })
    }

    /// 数量乘法
    pub fn scale(&self, scalar: f64) -> Self {
        Self {
            elem: self.elem.iter().map(|x| x * scalar).collect(),
        }
    }

    /// 点积
    pub fn dot(&self, other: &Vector) -> VectorResult<f64> {
        if self.dim() != other.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        Ok(self
            .elem
            .iter()
            .zip(other.elem.iter())
            .map(|(a, b)| a * b)
            .sum())
    }

    /// 叉积 (仅适用于3维向量)
    pub fn cross(&self, other: &Vector) -> VectorResult<Self> {
        if self.dim() != 3 || other.dim() != 3 {
            return Err(VectorError::InvalidOperation(
                "叉积仅支持3维向量".to_string(),
            ));
        }
        let a = &self.elem;
        let b = &other.elem;
        Ok(Self {
            elem: vec![
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ],
        })
    }

    /// 元素级乘法 (Hadamard积)
    pub fn elem_mul(&self, other: &Vector) -> VectorResult<Self> {
        if self.dim() != other.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        Ok(Self {
            elem: self
                .elem
                .iter()
                .zip(other.elem.iter())
                .map(|(a, b)| a * b)
                .collect(),
        })
    }

    /// 元素级除法
    pub fn elem_div(&self, other: &Vector) -> VectorResult<Self> {
        if self.dim() != other.dim() {
            return Err(VectorError::InvalidOperation("向量维度不匹配".to_string()));
        }
        for &val in &other.elem {
            if val == 0.0 {
                return Err(VectorError::InvalidOperation("除数不能为零".to_string()));
            }
        }
        Ok(Self {
            elem: self
                .elem
                .iter()
                .zip(other.elem.iter())
                .map(|(a, b)| a / b)
                .collect(),
        })
    }

    /// 向量投影 (将self投影到other上)
    pub fn project(&self, other: &Vector) -> VectorResult<Self> {
        let dot = self.dot(other)?;
        let len_sq = other.elem.iter().map(|x| x * x).sum::<f64>();
        if len_sq == 0.0 {
            return Err(VectorError::InvalidOperation(
                "无法投影到零向量".to_string(),
            ));
        }
        Ok(other.scale(dot / len_sq))
    }

    /// 距离
    pub fn distance(&self, other: &Vector) -> VectorResult<f64> {
        Ok(self.sub(other)?.norm())
    }

    /// 夹角 (弧度)
    pub fn angle(&self, other: &Vector) -> VectorResult<f64> {
        let dot = self.dot(other)?;
        let len_prod = self.norm() * other.norm();
        if len_prod == 0.0 {
            return Err(VectorError::InvalidOperation("零向量没有夹角".to_string()));
        }
        Ok((dot / len_prod).acos())
    }
}

/// 向量数学模块
#[derive(Debug)]
pub struct VectorModule {
    /// 缓存的常用向量
    common_vec: HashMap<String, Vector>,
}

impl VectorModule {
    /// 创建新模块
    pub fn new() -> Self {
        let mut module = Self {
            common_vec: HashMap::new(),
        };
        module.init_common_vectors();
        module
    }

    /// 初始化常用向量
    fn init_common_vectors(&mut self) {
        // 2D基向量
        self.common_vec
            .insert("单位X".to_string(), Vector::from_slice(&[1.0, 0.0]));
        self.common_vec
            .insert("单位Y".to_string(), Vector::from_slice(&[0.0, 1.0]));

        // 3D基向量
        self.common_vec
            .insert("单位X3D".to_string(), Vector::from_slice(&[1.0, 0.0, 0.0]));
        self.common_vec
            .insert("单位Y3D".to_string(), Vector::from_slice(&[0.0, 1.0, 0.0]));
        self.common_vec
            .insert("单位Z3D".to_string(), Vector::from_slice(&[0.0, 0.0, 1.0]));
    }

    /// 获取常用向量
    pub fn get_common_vector(&self, name: &str) -> Option<&Vector> {
        self.common_vec.get(name)
    }

    /// 向量化运算 - 对数组中每个元素应用函数
    pub fn vectorize(&self, data: &[f64], func: fn(f64) -> f64) -> Vec<f64> {
        data.iter().map(|&x| func(x)).collect()
    }

    /// 向量化 - 平方根
    pub fn vec_sqrt(&self, data: &[f64]) -> VectorResult<Vec<f64>> {
        let mut result = Vec::with_capacity(data.len());
        for &val in data {
            if val < 0.0 {
                return Err(VectorError::InvalidOperation(
                    "负数没有实数平方根".to_string(),
                ));
            }
            result.push(val.sqrt());
        }
        Ok(result)
    }

    /// 向量化 - 正弦
    pub fn vec_sin(&self, data: &[f64]) -> Vec<f64> {
        data.iter().map(|&x| x.sin()).collect()
    }

    /// 向量化 - 余弦
    pub fn vec_cos(&self, data: &[f64]) -> Vec<f64> {
        data.iter().map(|&x| x.cos()).collect()
    }

    /// 向量化 - 指数
    pub fn vec_exp(&self, data: &[f64]) -> Vec<f64> {
        data.iter().map(|&x| x.exp()).collect()
    }

    /// 向量化 - 自然对数
    pub fn vec_ln(&self, data: &[f64]) -> VectorResult<Vec<f64>> {
        let mut result = Vec::with_capacity(data.len());
        for &val in data {
            if val <= 0.0 {
                return Err(VectorError::InvalidOperation(
                    "对数函数的参数必须为正数".to_string(),
                ));
            }
            result.push(val.ln());
        }
        Ok(result)
    }

    /// 向量化 - 幂运算
    pub fn vec_pow(&self, data: &[f64], exponent: f64) -> Vec<f64> {
        data.iter().map(|&x| x.powf(exponent)).collect()
    }

    /// 向量化 - 绝对值
    pub fn vec_abs(&self, data: &[f64]) -> Vec<f64> {
        data.iter().map(|&x| x.abs()).collect()
    }

    /// 聚合函数 - 求和
    pub fn sum(&self, data: &[f64]) -> f64 {
        data.iter().sum()
    }

    /// 聚合函数 - 求积
    pub fn product(&self, data: &[f64]) -> f64 {
        data.iter().product()
    }

    /// 聚合函数 - 平均值
    pub fn mean(&self, data: &[f64]) -> VectorResult<f64> {
        if data.is_empty() {
            return Err(VectorError::InvalidOperation(
                "空数组没有平均值".to_string(),
            ));
        }
        Ok(self.sum(data) / data.len() as f64)
    }

    /// 聚合函数 - 最大值
    pub fn max_val(&self, data: &[f64]) -> VectorResult<f64> {
        data.iter()
            .max_by(|a, b| a.partial_cmp(b).unwrap())
            .copied()
            .ok_or_else(|| VectorError::InvalidOperation("空数组没有最大值".to_string()))
    }

    /// 聚合函数 - 最小值
    pub fn min_val(&self, data: &[f64]) -> VectorResult<f64> {
        data.iter()
            .min_by(|a, b| a.partial_cmp(b).unwrap())
            .copied()
            .ok_or_else(|| VectorError::InvalidOperation("空数组没有最小值".to_string()))
    }

    /// 统计函数 - 方差
    pub fn variance(&self, data: &[f64]) -> VectorResult<f64> {
        let mean = self.mean(data)?;
        let sum_sq = data.iter().map(|x| (x - mean).powi(2)).sum::<f64>();
        Ok(sum_sq / data.len() as f64)
    }

    /// 统计函数 - 标准差
    pub fn std_dev(&self, data: &[f64]) -> VectorResult<f64> {
        Ok(self.variance(data)?.sqrt())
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
        assert_eq!(v.elem, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn test_vector_add() {
        let v1 = Vector::from_slice(&[1.0, 2.0]);
        let v2 = Vector::from_slice(&[3.0, 4.0]);
        let result = v1.add(&v2).unwrap();
        assert_eq!(result.elem, vec![4.0, 6.0]);
    }

    #[test]
    fn test_dot_product() {
        let v1 = Vector::from_slice(&[1.0, 2.0, 3.0]);
        let v2 = Vector::from_slice(&[4.0, 5.0, 6.0]);
        let result = v1.dot(&v2).unwrap();
        assert_eq!(result, 32.0); // 1*4 + 2*5 + 3*6 = 32
    }

    #[test]
    fn test_vectorized_ops() {
        let module = VectorModule::new();
        let data = vec![1.0, 4.0, 9.0, 16.0];
        let result = module.vec_sqrt(&data).unwrap();
        assert_eq!(result, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn test_stats_fns() {
        let module = VectorModule::new();
        let data = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(module.sum(&data), 15.0);
        assert_eq!(module.mean(&data).unwrap(), 3.0);
        assert_eq!(module.max_val(&data).unwrap(), 5.0);
        assert_eq!(module.min_val(&data).unwrap(), 1.0);
    }
}
