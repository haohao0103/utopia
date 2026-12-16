//! 向量列的值类型（OB 的 `VECTOR(N)`）。
//!
//! OB 的向量列走 MySQL 协议时**没有二进制 wire 格式**：读回来是 JSON 数组文本
//! （`[1,2,3]`，列类型报 `MYSQL_TYPE_STRING`），写入也是绑一个字符串字面量。
//! 所以这里就是 `Vec<f32>` 加一层 sqlx 的文本编解码，没有 pgvector 那套
//! PG 二进制格式。
//!
//! 编解码一律委托给文本：读走 `Vec<u8>`（`[u8]` 的 `compatible()` 认 `String` /
//! `Blob` 等所有字符串类列，且**不看 BINARY 标志**——`str` 的实现会看，OB 的向量列
//! 一旦带 binary 标志就会被判成类型不匹配）；写走 `str`（`[u8]` 的 `type_info()`
//! 是带 BINARY 标志的 Blob，而 OB 的向量列**拒绝带 binary 标志的参数**——
//! `UPDATE chunks SET embedding = ?` 直接报 1210 Invalid argument，
//! 维度对不对都一样；文本参数才收）。

use serde::{Deserialize, Serialize};
use sqlx::mysql::{MySql, MySqlTypeInfo, MySqlValueRef};
use sqlx::{Decode, Encode, Type};

/// 一条嵌入向量。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Vector(Vec<f32>);

impl From<Vec<f32>> for Vector {
    fn from(v: Vec<f32>) -> Self {
        Vector(v)
    }
}

impl Vector {
    pub fn to_vec(&self) -> Vec<f32> {
        self.0.clone()
    }

    pub fn as_slice(&self) -> &[f32] {
        &self.0
    }

    pub fn dims(&self) -> usize {
        self.0.len()
    }

    /// OB 认的文本字面量（`[1,2,3]`）
    pub fn to_literal(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_else(|_| "[]".to_string())
    }

    pub fn parse(text: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(text).map(Vector)
    }
}

impl Type<MySql> for Vector {
    fn type_info() -> MySqlTypeInfo {
        // 参数必须是文本类型：`[u8]` 的 type_info 是带 BINARY 标志的 Blob，
        // OB 的向量列不收（1210 Invalid argument）
        <str as Type<MySql>>::type_info()
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        // 读回来是 JSON 数组文本，列类型报 STRING 且可能带 binary 标志——
        // `str` 的 compatible 会看 binary 标志而判不兼容，所以这里照旧委托给 `[u8]`
        <Vec<u8> as Type<MySql>>::compatible(ty)
    }
}

impl Encode<'_, MySql> for Vector {
    fn encode_by_ref(
        &self,
        buf: &mut <MySql as sqlx::Database>::ArgumentBuffer<'_>,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        let literal = self.to_literal();
        <&str as Encode<MySql>>::encode(literal.as_str(), buf)
    }
}

impl Decode<'_, MySql> for Vector {
    fn decode(value: MySqlValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        let bytes = <Vec<u8> as Decode<MySql>>::decode(value)?;
        Ok(Vector::parse(&bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vector_round_trips_through_ob_text() {
        let v = Vector::from(vec![1.0, -0.25, 0.5]);
        assert_eq!(v.to_literal(), "[1.0,-0.25,0.5]");
        assert_eq!(Vector::parse(v.to_literal().as_bytes()).unwrap(), v);
        assert_eq!(v.dims(), 3);
        assert_eq!(v.as_slice(), &[1.0, -0.25, 0.5]);
    }

    #[test]
    fn ob_spaced_text_parses_too() {
        assert_eq!(
            Vector::parse(b"[1, 0, 0]").unwrap(),
            Vector::from(vec![1.0, 0.0, 0.0])
        );
    }
}