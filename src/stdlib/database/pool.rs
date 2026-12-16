// 网络后端（PostgreSQL / MySQL）的连接池。
//
// 为什么池在这一层而不在驱动里：设计文档原则 2 —— Go 的 `database/sql` 统一池化，
// JDBC 不管于是每个项目自己选 HikariCP。这里跟 Go 走。
//
// 为什么只用 r2d2 核心、不用 r2d2_postgres / r2d2_mysql：`后端` 枚举已经把两家
// 驱动收成同一组方法，要池化的是 `后端` 而不是 `postgres::Client`。用官方适配器
// 反而得按后端切成两个不同类型的池，把刚统一好的分发再拆开一遍；而
// `ManageConnection` 一共就三个方法，自己实现比拆分发便宜得多。
//
// SQLite **不进这里**。它是文件库，rusqlite 的 Connection 也不是那个用法，
// 池化只会把 `database is locked` 引进来（见 database/句柄.rs 的分派）。

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

type PooledConn = r2d2::PooledConnection<BackendManager>;

/// 一个事务句柄独占的连接。
///
/// 放进 `Arc<Mutex<..>>` 而不是直接塞进事务表：塞进表的话，用事务时要么全程握着
/// 表锁（所有事务被串成一条队），要么把连接从表里摘出来用完再放回（这期间别处看
/// 这个事务句柄就像「已结束」）。一层薄锁两个问题都没有。
/// `None` 表示已提交/回滚，连接已归还池子。
type TxSlot = Arc<Mutex<Option<PooledConn>>>;

/// 池参数。**默认值刻意保守** —— PG 的 `max_connections` 默认才 100，
/// 一个应用吃掉几十条不礼貌；qi 应用普遍是「一个句柄全局复用」，8 条足够把
/// 请求并行度撑起来。
struct PoolConfig {
    max_conns: u32,
    acquire_timeout: Duration,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_conns: 8,
            acquire_timeout: Duration::from_millis(5000),
        }
    }
}

/// 池参数走**连接串查询串**：
///
/// ```text
/// postgres://qi:pw@127.0.0.1:45432/qi_dev?pool_max=8&pool_timeout_ms=5000
/// mysql://qi:pw@127.0.0.1:43306/qi_dev?pool_max=4
/// ```
///
/// 选查询串而不选环境变量：一个进程连多个库是常态（主库 + 统计库），
/// 环境变量没法分别配。`pool_` 前缀的参数在发给驱动**之前**摘掉 ——
/// postgres / mysql 两个 crate 见到不认识的参数会直接拒连，不摘就连不上。
/// 其余查询参数（`sslmode`、`connect_timeout`…）原样透传给驱动。
fn strip_pool_params(conn_str: &str) -> (String, PoolConfig) {
    let mut config = PoolConfig::default();
    let Some((leading, query)) = conn_str.split_once('?') else {
        return (conn_str.to_string(), config);
    };

    let mut driver_left: Vec<&str> = Vec::new();
    for entry in query.split('&').filter(|entry| !entry.is_empty()) {
        let (key, val) = entry.split_once('=').unwrap_or((entry, ""));
        match key {
            // 解析不出数字就用默认值：连接串里写错一个池参数，不该让整个应用连不上库。
            "pool_max" => {
                if let Ok(num) = val.parse::<u32>() {
                    config.max_conns = num.max(1);
                }
            }
            "pool_timeout_ms" => {
                if let Ok(millis) = val.parse::<u64>() {
                    config.acquire_timeout = Duration::from_millis(millis.max(1));
                }
            }
            _ => driver_left.push(entry),
        }
    }

    let clean_str = if driver_left.is_empty() {
        leading.to_string()
    } else {
        format!("{}?{}", leading, driver_left.join("&"))
    };
    (clean_str, config)
}

/// 只有网络后端进池。判据与 `后端::打开` 的 scheme 分发保持一致。
fn is_network_dsn(conn_str: &str) -> bool {
    let lower = conn_str.to_ascii_lowercase();
    lower.starts_with("postgres://")
        || lower.starts_with("postgresql://")
        || lower.starts_with("mysql://")
}

/// r2d2 的连接管理器。建连接就是走原来那条 `后端::打开`，所以池化没有引入
/// 第二套连接逻辑（TLS、参数解析、scheme 分发都还是那一份）。
struct BackendManager {
    conn_str: String,
}

impl r2d2::ManageConnection for BackendManager {
    type Connection = DbBackend;
    type Error = DbError;

    fn connect(&self) -> Result<DbBackend, DbError> {
        DbBackend::open(&self.conn_str)
    }

    fn is_valid(&self, conn: &mut DbBackend) -> Result<(), DbError> {
        conn.ping()
    }

    fn has_broken(&self, conn: &mut DbBackend) -> bool {
        conn.is_broken()
    }
}

/// 一个 qi 库句柄背后的池。
struct NetPool {
    pool: r2d2::Pool<BackendManager>,
    name: &'static str,
    /// 旧 API（`开始事务` → `执行` → `提交`）钉住的那条连接。
    ///
    /// 旧 API 的事务开在**连接句柄**上，之后每一句 `执行(库, …)` 都必须落到同一条
    /// 物理连接：BEGIN 在连接 A、INSERT 跑到连接 B、COMMIT 又在连接 C 的话，
    /// 数据静默写错还不报错。所以这条连接被独占到提交/回滚为止，期间整个句柄的
    /// 无参 `执行/查询` 都走它 —— 与池化前逐字节同义。
    conn_tx: Mutex<Option<PooledConn>>,
    /// 新 API（`开启事务` → `事务执行参数` → `提交事务`）：事务句柄 → 独占的连接。
    /// 与旧 API 不同，这些事务**彼此并行**，各占一条连接 —— 这正是池化的目的
    /// （qi-web 每个请求一个事务，池化前它们全排在唯一那条连接上）。
    tx_map: Mutex<HashMap<i64, TxSlot>>,
    /// 「最后插入 id」在三家后端都是**会话态**（rowid / lastval() / LAST_INSERT_ID()），
    /// 一池多连接之后再问哪条连接都可能答错，所以在句柄这层记住写语句刚返回的那个值。
    last_insert: AtomicI64,
}

impl NetPool {
    fn new(conn_str: &str) -> Result<NetPool, DbError> {
        let (clean_str, config) = strip_pool_params(conn_str);
        let name = if clean_str.to_ascii_lowercase().starts_with("mysql://") {
            "mysql"
        } else {
            "postgres"
        };

        let pool = r2d2::Pool::builder()
            .max_size(config.max_conns)
            // 常备一条：`数据库.连接()` 必须在连不上时当场返回 -1（12+ 个应用都靠这个
            // 判断），而不是先给个句柄、等第一次查询才炸。min_idle=1 让 build() 去建
            // 那一条并把失败带回来。
            .min_idle(Some(1))
            .connection_timeout(config.acquire_timeout)
            // 借出前探活：服务端重启 / idle timeout 之后池里会留僵尸连接，
            // 不探活就是把「连接已关闭」直接甩给业务。
            .test_on_check_out(true)
            .build(BackendManager {
                conn_str: clean_str
            })
            .map_err(|err| DbError::new(format!("连接池初始化失败: {err}")))?;

        Ok(NetPool {
            pool,
            name,
            conn_tx: Mutex::new(None),
            tx_map: Mutex::new(HashMap::new()),
            last_insert: AtomicI64::new(0),
        })
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn checkout(&self) -> Result<PooledConn, DbError> {
        self.pool
            .get()
            .map_err(|err| DbError::new(format!("从连接池取连接失败: {err}")))
    }

    /// 0 表示这条语句没产生自增主键（或这条物理连接压根没插过），
    /// 写进去只会把上一次的真值冲掉。
    fn record_last_insert_id(&self, num_id: i64) {
        if num_id != 0 {
            self.last_insert.store(num_id, Ordering::Relaxed);
        }
    }

    /// 无参语句的落点：连接级事务开着就走钉住的那条，否则临时借一条。
    fn with_pinned_or_pooled<T>(
        &self,
        op: impl FnOnce(&mut DbBackend) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let mut pinned = self.conn_tx.lock().unwrap();
        if let Some(conn) = pinned.as_mut() {
            return op(conn);
        }
        drop(pinned);
        let mut conn = self.checkout()?;
        op(&mut conn)
    }

    fn exec(&self, sql: &str) -> Result<usize, DbError> {
        let (row_count, num_id) = self.with_pinned_or_pooled(|conn| {
            let row_count = conn.exec(sql)?;
            Ok((row_count, conn.last_insert_id()))
        })?;
        self.record_last_insert_id(num_id);
        Ok(row_count)
    }

    fn query(&self, sql: &str) -> Result<String, DbError> {
        self.with_pinned_or_pooled(|conn| conn.query(sql, &[]))
    }

    /// 参数化语句在连接级事务期间一律拒绝 —— 与池化前的单连接语义一字不差
    /// （`ConnectionState.active_transaction.is_some()` 时直接失败）。
    fn reject_conn_tx(&self) -> Result<(), DbError> {
        if self.conn_tx.lock().unwrap().is_some() {
            return Err(DbError::new("数据库连接正被事务占用"));
        }
        Ok(())
    }

    fn exec_params(&self, sql: &str, params: &[ParamValue]) -> Result<(usize, i64), DbError> {
        self.reject_conn_tx()?;
        let mut conn = self.checkout()?;
        let result = conn.exec_params(sql, params)?;
        self.record_last_insert_id(result.1);
        Ok(result)
    }

    fn query_params(&self, sql: &str, params: &[ParamValue]) -> Result<String, DbError> {
        self.reject_conn_tx()?;
        let mut conn = self.checkout()?;
        conn.query(sql, params)
    }

    fn last_insert_id(&self) -> i64 {
        self.last_insert.load(Ordering::Relaxed)
    }

    // ── 旧 API：事务开在连接句柄上 ──────────────────────────────────────────

    fn begin_conn_tx(&self) -> Result<(), DbError> {
        let mut pinned = self.conn_tx.lock().unwrap();
        if pinned.is_some() {
            return Err(DbError::new("连接上已有活动事务"));
        }
        if !self.tx_map.lock().unwrap().is_empty() {
            return Err(DbError::new("连接正被事务句柄占用"));
        }
        let mut conn = self.checkout()?;
        conn.run_tx(TxAction::Begin)?;
        *pinned = Some(conn);
        Ok(())
    }

    fn end_conn_tx(&self, action: TxAction) -> Result<(), DbError> {
        let mut pinned = self.conn_tx.lock().unwrap();
        let Some(conn) = pinned.as_mut() else {
            return Err(DbError::new("连接上没有活动事务"));
        };
        conn.run_tx(action)?;
        // 成功才归还；失败时保持钉住（与单连接一致：提交失败不清 active_transaction，
        // 调用方还能回滚）。
        pinned.take();
        Ok(())
    }

    // ── 新 API：事务句柄独占一条连接 ────────────────────────────────────────

    fn begin_tx(&self, tx_id: i64) -> Result<(), DbError> {
        if self.conn_tx.lock().unwrap().is_some() {
            return Err(DbError::new("连接正被连接级事务占用"));
        }
        let mut conn = self.checkout()?;
        conn.run_tx(TxAction::BeginExclusive)?;
        self.tx_map
            .lock()
            .unwrap()
            .insert(tx_id, Arc::new(Mutex::new(Some(conn))));
        Ok(())
    }

    fn get_tx_slot(&self, tx_id: i64) -> Result<TxSlot, DbError> {
        self.tx_map
            .lock()
            .unwrap()
            .get(&tx_id)
            .cloned()
            .ok_or_else(|| DbError::new("事务句柄无效"))
    }

    fn tx_exec_params(
        &self,
        tx_id: i64,
        sql: &str,
        params: &[ParamValue],
    ) -> Result<(usize, i64), DbError> {
        let slot = self.get_tx_slot(tx_id)?;
        let mut guard = slot.lock().unwrap();
        let conn = guard.as_mut().ok_or_else(|| DbError::new("事务已结束"))?;
        let result = conn.exec_params(sql, params)?;
        drop(guard);
        self.record_last_insert_id(result.1);
        Ok(result)
    }

    fn tx_query_params(
        &self,
        tx_id: i64,
        sql: &str,
        params: &[ParamValue],
    ) -> Result<String, DbError> {
        let slot = self.get_tx_slot(tx_id)?;
        let mut guard = slot.lock().unwrap();
        let conn = guard.as_mut().ok_or_else(|| DbError::new("事务已结束"))?;
        conn.query(sql, params)
    }

    fn end_tx(&self, tx_id: i64, action: TxAction) -> Result<(), DbError> {
        let slot = self
            .tx_map
            .lock()
            .unwrap()
            .remove(&tx_id)
            .ok_or_else(|| DbError::new("事务句柄无效"))?;
        let mut guard = slot.lock().unwrap();
        let mut conn = guard.take().ok_or_else(|| DbError::new("事务已结束"))?;
        let result = conn.run_tx(action);
        // 提交失败的连接可能还挂着事务，直接还回池子会污染下一个借它的人。
        if result.is_err() {
            let _ = conn.run_tx(TxAction::Rollback);
        }
        result // 连接 在此 drop —— 归还池子
    }

    /// 关闭句柄：把所有被事务独占的连接回滚并还回池子（否则池子慢慢漏干），
    /// 返回需要作废的事务句柄号。
    fn close(&self) -> Vec<i64> {
        if let Some(mut conn) = self.conn_tx.lock().unwrap().take() {
            let _ = conn.run_tx(TxAction::Rollback);
        }
        let tx_map = std::mem::take(&mut *self.tx_map.lock().unwrap());
        tx_map
            .into_iter()
            .map(|(tx_id, slot)| {
                if let Some(mut conn) = slot.lock().unwrap().take() {
                    let _ = conn.run_tx(TxAction::Rollback);
                }
                tx_id
            })
            .collect()
    }
}
