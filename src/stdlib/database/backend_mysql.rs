// MySQL 后端（同步 `mysql` crate）。
//
// 整份文件被 database_ffi.rs 里 `#[cfg(feature = "db-mysql")] include!` 进来，
// 所以内部不再逐项加 cfg。占位符与 SQLite 同为 `?`，不需要方言改写。

use mysql::consts::ColumnType;
use mysql::prelude::Queryable;
use mysql::{Conn, Opts, Params, Row as MySQLRow, Value as MySQLValue};

/// `最后插入` 自己缓存，不直接透传 `Conn::last_insert_id()`。
///
/// 后者读的是**最近一个 OK 包**里的值：紧跟一条 SELECT 或 COMMIT 之后就归 0，
/// 而 SQLite 的 `last_insert_rowid()` 和 PG 的 `lastval()` 都是会话内持续有效的。
/// 三个后端语义要一致，所以只在拿到非 0 时更新。
struct MysqlConn {
    conn: Conn,
    last_insert: i64,
}

fn to_mysql_err(err: mysql::Error) -> DbError {
    DbError::new(err.to_string())
}

impl MysqlConn {
    fn open(conn_str: &str) -> Result<MysqlConn, DbError> {
        let option_val = Opts::from_url(conn_str).map_err(|err| DbError::new(err.to_string()))?;
        Ok(MysqlConn {
            conn: Conn::new(option_val).map_err(to_mysql_err)?,
            last_insert: 0,
        })
    }

    fn exec(&mut self, sql: &str) -> Result<usize, DbError> {
        // 文本协议：DDL 和多语句都能过，返回值只要影响行数。
        self.conn.query_drop(sql).map_err(to_mysql_err)?;
        self.record_last_insert_id();
        Ok(self.conn.affected_rows() as usize)
    }

    fn exec_params(&mut self, sql: &str, params: &[ParamValue]) -> Result<(usize, i64), DbError> {
        self.conn
            .exec_drop(sql, to_mysql_param(params))
            .map_err(to_mysql_err)?;
        let row_count = self.conn.affected_rows() as usize;
        self.record_last_insert_id();
        Ok((row_count, self.last_insert))
    }

    fn record_last_insert_id(&mut self) {
        let new_val = self.conn.last_insert_id() as i64;
        if new_val != 0 {
            self.last_insert = new_val;
        }
    }

    fn query(&mut self, sql: &str, params: &[ParamValue]) -> Result<String, DbError> {
        // 一律走预处理（二进制协议）：文本协议把整数也当字节串返回，
        // JSON 里就会变成 "3" 而不是 3，跟 SQLite/PG 的结果对不上。
        let rows: Vec<MySQLRow> = self
            .conn
            .exec(sql, to_mysql_param(params))
            .map_err(to_mysql_err)?;
        let result: Vec<JsonValue> = rows.iter().map(mysql_row_to_json).collect();
        Ok(JsonValue::Array(result).to_string())
    }

    fn run_tx(&mut self, action: TxAction) -> Result<(), DbError> {
        let sql = match action {
            TxAction::Begin | TxAction::BeginExclusive => "START TRANSACTION",
            TxAction::Commit => "COMMIT",
            TxAction::Rollback => "ROLLBACK",
        };
        self.conn.query_drop(sql).map_err(to_mysql_err)
    }

    fn last_insert_id(&mut self) -> i64 {
        self.last_insert
    }

    /// COM_PING 是最便宜的往返（不解析 SQL、不走查询路径），服务端重启后
    /// 这里会立刻报错，连接池据此丢弃僵尸连接。
    fn ping(&mut self) -> Result<(), DbError> {
        self.conn.ping().map_err(to_mysql_err)
    }
}

fn to_mysql_param(params: &[ParamValue]) -> Params {
    if params.is_empty() {
        return Params::Empty;
    }
    Params::Positional(
        params
            .iter()
            .map(|val| match val {
                ParamValue::Null => MySQLValue::NULL,
                // MySQL 没有真正的布尔，TINYINT(1) 就是 0/1，与 SQLite 一致。
                ParamValue::Bool(val) => MySQLValue::Int(i64::from(*val)),
                ParamValue::Int(val) => MySQLValue::Int(*val),
                ParamValue::Float(val) => MySQLValue::Double(*val),
                ParamValue::Text(val) => MySQLValue::Bytes(val.as_bytes().to_vec()),
            })
            .collect(),
    )
}

fn mysql_row_to_json(row: &MySQLRow) -> JsonValue {
    let mut obj = serde_json::Map::new();
    let list: Vec<(String, ColumnType)> = row
        .columns_ref()
        .iter()
        .map(|col| (col.name_str().to_string(), col.column_type()))
        .collect();
    for (seq, (col_name, col_type)) in list.iter().enumerate() {
        let val = row
            .as_ref(seq)
            .map_or(JsonValue::Null, |val| decode_mysql_val(*col_type, val));
        obj.insert(col_name.clone(), val);
    }
    JsonValue::Object(obj)
}

fn decode_mysql_val(col_type: ColumnType, val: &MySQLValue) -> JsonValue {
    match val {
        MySQLValue::NULL => JsonValue::Null,
        MySQLValue::Int(val) => json!(val),
        MySQLValue::UInt(val) => json!(val),
        MySQLValue::Float(val) => json!(f64::from(*val)),
        MySQLValue::Double(val) => json!(val),
        // 年月日时分秒微秒 → 有时分秒才带出来，纯 DATE 列不该拖个 00:00:00 尾巴。
        MySQLValue::Date(year, month, day_num, hour, minute, second, micros) => {
            if *hour == 0
                && *minute == 0
                && *second == 0
                && *micros == 0
                && col_type == ColumnType::MYSQL_TYPE_DATE
            {
                json!(format!("{year:04}-{month:02}-{day_num:02}"))
            } else if *micros == 0 {
                json!(format!("{year:04}-{month:02}-{day_num:02} {hour:02}:{minute:02}:{second:02}"))
            } else {
                json!(format!(
                    "{year:04}-{month:02}-{day_num:02} {hour:02}:{minute:02}:{second:02}.{micros:06}"
                ))
            }
        }
        MySQLValue::Time(neg, day, hour, minute, second, micros) => {
            let hour_num = u32::from(*hour) + day * 24;
            let sign = if *neg { "-" } else { "" };
            if *micros == 0 {
                json!(format!("{sign}{hour_num:02}:{minute:02}:{second:02}"))
            } else {
                json!(format!("{sign}{hour_num:02}:{minute:02}:{second:02}.{micros:06}"))
            }
        }
        MySQLValue::Bytes(bytes) => decode_mysql_bytes(col_type, bytes),
    }
}

fn decode_mysql_bytes(col_type: ColumnType, bytes: &[u8]) -> JsonValue {
    // DECIMAL 走的就是这条：MySQL 以文本回传，直接当字符串留住精度（设计文档 4.2）。
    if col_type == ColumnType::MYSQL_TYPE_JSON {
        return std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(JsonValue::Null);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => JsonValue::String(text.to_string()),
        // 真二进制列（BLOB / VARBINARY）转 base64，别丢数据也别塞坏 UTF-8。
        Err(_) => JsonValue::String(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            bytes,
        )),
    }
}
