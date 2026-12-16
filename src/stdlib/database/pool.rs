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
    最大连接数: u32,
    获取超时: Duration,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            最大连接数: 8,
            获取超时: Duration::from_millis(5000),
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
fn strip_pool_params(连接串: &str) -> (String, PoolConfig) {
    let mut 配置 = PoolConfig::default();
    let Some((前段, 查询)) = 连接串.split_once('?') else {
        return (连接串.to_string(), 配置);
    };

    let mut 留给驱动: Vec<&str> = Vec::new();
    for 一项 in 查询.split('&').filter(|一项| !一项.is_empty()) {
        let (键, 值) = 一项.split_once('=').unwrap_or((一项, ""));
        match 键 {
            // 解析不出数字就用默认值：连接串里写错一个池参数，不该让整个应用连不上库。
            "pool_max" => {
                if let Ok(数) = 值.parse::<u32>() {
                    配置.最大连接数 = 数.max(1);
                }
            }
            "pool_timeout_ms" => {
                if let Ok(毫秒) = 值.parse::<u64>() {
                    配置.获取超时 = Duration::from_millis(毫秒.max(1));
                }
            }
            _ => 留给驱动.push(一项),
        }
    }

    let 干净串 = if 留给驱动.is_empty() {
        前段.to_string()
    } else {
        format!("{}?{}", 前段, 留给驱动.join("&"))
    };
    (干净串, 配置)
}

/// 只有网络后端进池。判据与 `后端::打开` 的 scheme 分发保持一致。
fn is_network_dsn(连接串: &str) -> bool {
    let 小写 = 连接串.to_ascii_lowercase();
    小写.starts_with("postgres://")
        || 小写.starts_with("postgresql://")
        || 小写.starts_with("mysql://")
}

/// r2d2 的连接管理器。建连接就是走原来那条 `后端::打开`，所以池化没有引入
/// 第二套连接逻辑（TLS、参数解析、scheme 分发都还是那一份）。
struct BackendManager {
    连接串: String,
}

impl r2d2::ManageConnection for BackendManager {
    type Connection = DbBackend;
    type Error = DbError;

    fn connect(&self) -> Result<DbBackend, DbError> {
        DbBackend::open(&self.连接串)
    }

    fn is_valid(&self, 连接: &mut DbBackend) -> Result<(), DbError> {
        连接.ping()
    }

    fn has_broken(&self, 连接: &mut DbBackend) -> bool {
        连接.is_broken()
    }
}

/// 一个 qi 库句柄背后的池。
struct NetPool {
    池: r2d2::Pool<BackendManager>,
    名称: &'static str,
    /// 旧 API（`开始事务` → `执行` → `提交`）钉住的那条连接。
    ///
    /// 旧 API 的事务开在**连接句柄**上，之后每一句 `执行(库, …)` 都必须落到同一条
    /// 物理连接：BEGIN 在连接 A、INSERT 跑到连接 B、COMMIT 又在连接 C 的话，
    /// 数据静默写错还不报错。所以这条连接被独占到提交/回滚为止，期间整个句柄的
    /// 无参 `执行/查询` 都走它 —— 与池化前逐字节同义。
    连接级事务: Mutex<Option<PooledConn>>,
    /// 新 API（`开启事务` → `事务执行参数` → `提交事务`）：事务句柄 → 独占的连接。
    /// 与旧 API 不同，这些事务**彼此并行**，各占一条连接 —— 这正是池化的目的
    /// （qi-web 每个请求一个事务，池化前它们全排在唯一那条连接上）。
    事务表: Mutex<HashMap<i64, TxSlot>>,
    /// 「最后插入 id」在三家后端都是**会话态**（rowid / lastval() / LAST_INSERT_ID()），
    /// 一池多连接之后再问哪条连接都可能答错，所以在句柄这层记住写语句刚返回的那个值。
    最后插入: AtomicI64,
}

impl NetPool {
    fn new(连接串: &str) -> Result<NetPool, DbError> {
        let (干净串, 配置) = strip_pool_params(连接串);
        let 名称 = if 干净串.to_ascii_lowercase().starts_with("mysql://") {
            "mysql"
        } else {
            "postgres"
        };

        let 池 = r2d2::Pool::builder()
            .max_size(配置.最大连接数)
            // 常备一条：`数据库.连接()` 必须在连不上时当场返回 -1（12+ 个应用都靠这个
            // 判断），而不是先给个句柄、等第一次查询才炸。min_idle=1 让 build() 去建
            // 那一条并把失败带回来。
            .min_idle(Some(1))
            .connection_timeout(配置.获取超时)
            // 借出前探活：服务端重启 / idle timeout 之后池里会留僵尸连接，
            // 不探活就是把「连接已关闭」直接甩给业务。
            .test_on_check_out(true)
            .build(BackendManager {
                连接串: 干净串
            })
            .map_err(|错误| DbError::new(format!("连接池初始化失败: {错误}")))?;

        Ok(NetPool {
            池,
            名称,
            连接级事务: Mutex::new(None),
            事务表: Mutex::new(HashMap::new()),
            最后插入: AtomicI64::new(0),
        })
    }

    fn name(&self) -> &'static str {
        self.名称
    }

    fn checkout(&self) -> Result<PooledConn, DbError> {
        self.池
            .get()
            .map_err(|错误| DbError::new(format!("从连接池取连接失败: {错误}")))
    }

    /// 0 表示这条语句没产生自增主键（或这条物理连接压根没插过），
    /// 写进去只会把上一次的真值冲掉。
    fn record_last_insert_id(&self, 编号: i64) {
        if 编号 != 0 {
            self.最后插入.store(编号, Ordering::Relaxed);
        }
    }

    /// 无参语句的落点：连接级事务开着就走钉住的那条，否则临时借一条。
    fn with_pinned_or_pooled<T>(
        &self,
        操作: impl FnOnce(&mut DbBackend) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let mut 钉住 = self.连接级事务.lock().unwrap();
        if let Some(连接) = 钉住.as_mut() {
            return 操作(连接);
        }
        drop(钉住);
        let mut 连接 = self.checkout()?;
        操作(&mut 连接)
    }

    fn exec(&self, sql: &str) -> Result<usize, DbError> {
        let (行数, 编号) = self.with_pinned_or_pooled(|连接| {
            let 行数 = 连接.exec(sql)?;
            Ok((行数, 连接.last_insert_id()))
        })?;
        self.record_last_insert_id(编号);
        Ok(行数)
    }

    fn query(&self, sql: &str) -> Result<String, DbError> {
        self.with_pinned_or_pooled(|连接| 连接.query(sql, &[]))
    }

    /// 参数化语句在连接级事务期间一律拒绝 —— 与池化前的单连接语义一字不差
    /// （`ConnectionState.active_transaction.is_some()` 时直接失败）。
    fn reject_conn_tx(&self) -> Result<(), DbError> {
        if self.连接级事务.lock().unwrap().is_some() {
            return Err(DbError::new("数据库连接正被事务占用"));
        }
        Ok(())
    }

    fn exec_params(&self, sql: &str, 参数: &[ParamValue]) -> Result<(usize, i64), DbError> {
        self.reject_conn_tx()?;
        let mut 连接 = self.checkout()?;
        let 结果 = 连接.exec_params(sql, 参数)?;
        self.record_last_insert_id(结果.1);
        Ok(结果)
    }

    fn query_params(&self, sql: &str, 参数: &[ParamValue]) -> Result<String, DbError> {
        self.reject_conn_tx()?;
        let mut 连接 = self.checkout()?;
        连接.query(sql, 参数)
    }

    fn last_insert_id(&self) -> i64 {
        self.最后插入.load(Ordering::Relaxed)
    }

    // ── 旧 API：事务开在连接句柄上 ──────────────────────────────────────────

    fn begin_conn_tx(&self) -> Result<(), DbError> {
        let mut 钉住 = self.连接级事务.lock().unwrap();
        if 钉住.is_some() {
            return Err(DbError::new("连接上已有活动事务"));
        }
        if !self.事务表.lock().unwrap().is_empty() {
            return Err(DbError::new("连接正被事务句柄占用"));
        }
        let mut 连接 = self.checkout()?;
        连接.run_tx(TxAction::开始)?;
        *钉住 = Some(连接);
        Ok(())
    }

    fn end_conn_tx(&self, 动作: TxAction) -> Result<(), DbError> {
        let mut 钉住 = self.连接级事务.lock().unwrap();
        let Some(连接) = 钉住.as_mut() else {
            return Err(DbError::new("连接上没有活动事务"));
        };
        连接.run_tx(动作)?;
        // 成功才归还；失败时保持钉住（与单连接一致：提交失败不清 active_transaction，
        // 调用方还能回滚）。
        钉住.take();
        Ok(())
    }

    // ── 新 API：事务句柄独占一条连接 ────────────────────────────────────────

    fn begin_tx(&self, 事务号: i64) -> Result<(), DbError> {
        if self.连接级事务.lock().unwrap().is_some() {
            return Err(DbError::new("连接正被连接级事务占用"));
        }
        let mut 连接 = self.checkout()?;
        连接.run_tx(TxAction::独占开始)?;
        self.事务表
            .lock()
            .unwrap()
            .insert(事务号, Arc::new(Mutex::new(Some(连接))));
        Ok(())
    }

    fn get_tx_slot(&self, 事务号: i64) -> Result<TxSlot, DbError> {
        self.事务表
            .lock()
            .unwrap()
            .get(&事务号)
            .cloned()
            .ok_or_else(|| DbError::new("事务句柄无效"))
    }

    fn tx_exec_params(
        &self,
        事务号: i64,
        sql: &str,
        参数: &[ParamValue],
    ) -> Result<(usize, i64), DbError> {
        let 槽 = self.get_tx_slot(事务号)?;
        let mut 守 = 槽.lock().unwrap();
        let 连接 = 守.as_mut().ok_or_else(|| DbError::new("事务已结束"))?;
        let 结果 = 连接.exec_params(sql, 参数)?;
        drop(守);
        self.record_last_insert_id(结果.1);
        Ok(结果)
    }

    fn tx_query_params(
        &self,
        事务号: i64,
        sql: &str,
        参数: &[ParamValue],
    ) -> Result<String, DbError> {
        let 槽 = self.get_tx_slot(事务号)?;
        let mut 守 = 槽.lock().unwrap();
        let 连接 = 守.as_mut().ok_or_else(|| DbError::new("事务已结束"))?;
        连接.query(sql, 参数)
    }

    fn end_tx(&self, 事务号: i64, 动作: TxAction) -> Result<(), DbError> {
        let 槽 = self
            .事务表
            .lock()
            .unwrap()
            .remove(&事务号)
            .ok_or_else(|| DbError::new("事务句柄无效"))?;
        let mut 守 = 槽.lock().unwrap();
        let mut 连接 = 守.take().ok_or_else(|| DbError::new("事务已结束"))?;
        let 结果 = 连接.run_tx(动作);
        // 提交失败的连接可能还挂着事务，直接还回池子会污染下一个借它的人。
        if 结果.is_err() {
            let _ = 连接.run_tx(TxAction::回滚);
        }
        结果 // 连接 在此 drop —— 归还池子
    }

    /// 关闭句柄：把所有被事务独占的连接回滚并还回池子（否则池子慢慢漏干），
    /// 返回需要作废的事务句柄号。
    fn close(&self) -> Vec<i64> {
        if let Some(mut 连接) = self.连接级事务.lock().unwrap().take() {
            let _ = 连接.run_tx(TxAction::回滚);
        }
        let 事务表 = std::mem::take(&mut *self.事务表.lock().unwrap());
        事务表
            .into_iter()
            .map(|(事务号, 槽)| {
                if let Some(mut 连接) = 槽.lock().unwrap().take() {
                    let _ = 连接.run_tx(TxAction::回滚);
                }
                事务号
            })
            .collect()
    }
}
