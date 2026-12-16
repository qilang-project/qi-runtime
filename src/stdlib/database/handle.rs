// 连接句柄：qi 侧一个「库句柄」背后到底是什么东西。
//
// 池化前：句柄 = 一条物理连接 + 一把 Mutex，每次 `执行/查询` 都要抢这把锁。
// 对 SQLite 无所谓（本地文件、微秒级），对 PG/MySQL 是灾难 —— 锁被握住整个网络
// 往返，而应用侧的真实形态恰恰是「启动时 `数据库.连接()` 一次、句柄全局复用」
// （项目/看板/主程序.qi:49、项目/家有小奇/家庭.qi:46 …），于是 qi-web 并发下
// 所有请求都排在那一条连接上。
//
// 池化后：**只有网络后端**变成池，SQLite 一个字节都没动 —— 它是文件库，
// rusqlite 的 Connection 也不是那个用法，池化只会把 `database is locked` 引进来。
//
// 这一层还负责把两套事务 API 的语义收口，FFI 边界（database_ffi.rs）因此保持薄。

struct ConnectionState {
    conn: DbBackend,
    // 0 表示旧 API 开启的连接级事务，正数表示新事务句柄。
    active_transaction: Option<i64>,
}

/// 一个 qi 库句柄。
enum ConnHandle {
    /// SQLite：一条连接一把锁，与池化前逐字节同义。
    Single(Mutex<ConnectionState>),
    /// PostgreSQL / MySQL：一个池。
    #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
    Pool(NetPool),
}

impl ConnHandle {
    fn open(conn_str: &str) -> Result<ConnHandle, DbError> {
        #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
        if is_network_dsn(conn_str) {
            return NetPool::new(conn_str).map(ConnHandle::Pool);
        }
        Ok(ConnHandle::Single(Mutex::new(ConnectionState {
            conn: DbBackend::open(conn_str)?,
            active_transaction: None,
        })))
    }

    fn name(&self) -> String {
        match self {
            ConnHandle::Single(state) => state.lock().unwrap().conn.name().to_string(),
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.name().to_string(),
        }
    }

    // ── 连接句柄上的直接读写 ────────────────────────────────────────────────

    /// 无参执行。新 API 事务开着时，单连接后端拒绝（那条连接被事务独占）；
    /// 池后端不必拒绝 —— 事务占的是它自己那条，这里另借一条即可。
    fn exec(&self, sql: &str) -> Result<usize, DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if matches!(state.active_transaction, Some(tx_id) if tx_id > 0) {
                    return Err(DbError::new("连接正被事务句柄占用"));
                }
                state.conn.exec(sql)
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.exec(sql),
        }
    }

    fn query(&self, sql: &str) -> Result<String, DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if matches!(state.active_transaction, Some(tx_id) if tx_id > 0) {
                    return Err(DbError::new("连接正被事务句柄占用"));
                }
                state.conn.query(sql, &[])
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.query(sql),
        }
    }

    fn exec_params(&self, sql: &str, params: &[ParamValue]) -> Result<(usize, i64), DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction.is_some() {
                    return Err(DbError::new("数据库连接正被事务占用"));
                }
                state.conn.exec_params(sql, params)
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.exec_params(sql, params),
        }
    }

    fn query_params(&self, sql: &str, params: &[ParamValue]) -> Result<String, DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction.is_some() {
                    return Err(DbError::new("数据库连接正被事务占用"));
                }
                state.conn.query(sql, params)
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.query_params(sql, params),
        }
    }

    fn last_insert_id(&self) -> i64 {
        match self {
            ConnHandle::Single(state) => state.lock().unwrap().conn.last_insert_id(),
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.last_insert_id(),
        }
    }

    // ── 旧 API 事务（开在连接句柄上）────────────────────────────────────────

    fn begin_conn_tx(&self) -> Result<(), DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction.is_some() {
                    return Err(DbError::new("连接上已有活动事务"));
                }
                state.conn.run_tx(TxAction::Begin)?;
                state.active_transaction = Some(0);
                Ok(())
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.begin_conn_tx(),
        }
    }

    fn end_conn_tx(&self, action: TxAction) -> Result<(), DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction != Some(0) {
                    return Err(DbError::new("连接上没有活动的连接级事务"));
                }
                state.conn.run_tx(action)?;
                state.active_transaction = None;
                Ok(())
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.end_conn_tx(action),
        }
    }

    // ── 新 API 事务（独占一条连接）──────────────────────────────────────────

    fn begin_tx(&self, tx_id: i64) -> Result<(), DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction.is_some() {
                    return Err(DbError::new("连接上已有活动事务"));
                }
                state.conn.run_tx(TxAction::BeginExclusive)?;
                state.active_transaction = Some(tx_id);
                Ok(())
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.begin_tx(tx_id),
        }
    }

    fn tx_exec_params(
        &self,
        tx_id: i64,
        sql: &str,
        params: &[ParamValue],
    ) -> Result<(usize, i64), DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction != Some(tx_id) {
                    return Err(DbError::new("事务已结束"));
                }
                state.conn.exec_params(sql, params)
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.tx_exec_params(tx_id, sql, params),
        }
    }

    fn tx_query_params(
        &self,
        tx_id: i64,
        sql: &str,
        params: &[ParamValue],
    ) -> Result<String, DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction != Some(tx_id) {
                    return Err(DbError::new("事务已结束"));
                }
                state.conn.query(sql, params)
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.tx_query_params(tx_id, sql, params),
        }
    }

    fn end_tx(&self, tx_id: i64, action: TxAction) -> Result<(), DbError> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction != Some(tx_id) {
                    return Err(DbError::new("事务已结束"));
                }
                state.conn.run_tx(action)?;
                state.active_transaction = None;
                Ok(())
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.end_tx(tx_id, action),
        }
    }

    /// 关闭：回滚一切还开着的事务，返回要作废的事务句柄号。
    /// 池后端在这里把被事务独占的连接还回池子 —— 调用方忘了提交就断开时，
    /// 不还的话池子会慢慢漏干。
    fn close(&self) -> Vec<i64> {
        match self {
            ConnHandle::Single(state) => {
                let mut state = state.lock().unwrap();
                if state.active_transaction.is_some() {
                    let _ = state.conn.run_tx(TxAction::Rollback);
                }
                state
                    .active_transaction
                    .take()
                    .filter(|tx_id| *tx_id > 0)
                    .into_iter()
                    .collect()
            }
            #[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
            ConnHandle::Pool(pool) => pool.close(),
        }
    }
}
