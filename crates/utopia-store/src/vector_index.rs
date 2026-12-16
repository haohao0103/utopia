//! 向量索引由任务来建，不是一条编号迁移（0035）。
//!
//! OB 的向量列必须带维度（`embedding VECTOR(1024)`，建表时就写死），所以索引不再
//! 是 PG 上那条「按维度的部分表达式索引」，而是直接建在列上的 `CREATE VECTOR
//! INDEX`——一列一条，第二条会被 OB 拒（1235）。第一次写下向量时排一条任务，
//! 任务先看这一列上有没有向量索引，没有才建，所以重排无害。
//!
//! 读路径上有三条规矩，缺一条索引就悄悄不生效或悄悄少回：
//! 1. **维度写成字面量。** `vector_dims(col) = N` 把整数写进 SQL，绑定参数
//!    会让优化器证不出维度约束。用 [`same_dims`] 把整数写进 SQL。
//! 2. **距离写成函数。** OB 没有 `<=>`，也不认 `CAST(x AS VECTOR(N))`，
//!    余弦距离只有 [`distance`] 这一种写法（`cosine_distance(col, ?)`），
//!    查询向量按字符串字面量绑（`'[1,2,3]'`）。
//! 3. **近似扫描的停止条件由数据库定。** pgvector 0.8 靠 `hnsw.iterative_scan`
//!    一组会话参数放宽（原本的实测：关着回 3/24，开着回满）；OB 没有对应物，
//!    也没有事务级的 `SET LOCAL`，所以 [`relaxed_order`] 什么都不设。外层照旧
//!    补一次真排序（[`RESORT`]），保证回来的次序是精确的。
//!
//! 走不走索引由优化器定：小库它自己选精确路径，只有占表大头的库才走 HNSW。
//! 应用侧不设阈值——阈值是对优化器的猜测，猜错了两边都慢。

use sqlx::{Executor, MySqlPool, MySql, Transaction};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use utopia_core::{AppError, AppResult};

/// 任务种类，`main.rs` 的分发按这个名字认
pub const JOB_KIND: &str = "build_vector_index";

/// 建索引的进程内互斥（见 [`build`]）。OB 上没有 PG 的会话级咨询锁
/// （`pg_try_advisory_lock` 没有对应物，`GET_LOCK` 也报 1235 不支持），
/// 而同一列上第二条 `CREATE VECTOR INDEX` 会被 OB 自己拒掉，所以跨进程靠
/// 「先查再建」+ 容忍「这一列已有向量索引」，进程内再排一次队省得白建一遍。
pub(crate) fn build_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// OB 的 HNSW 向量索引维度上限（实测 4.3.5.6：`VECTOR(4096)` 建得成，`VECTOR(8192)`
/// 报 1235 `vec index dim larger than 4096 is not supported`）。列本身能到 16000，
/// 超过 4096 的维度建不了索引，查询照常走精确路径。
///
/// 原来写的是 pgvector 的 2000（`halfvec` 才到 4000），照搬过来会让
/// text-embedding-3-large（3072）**静默**退回全表精确扫描——建索引任务根本不排
pub const MAX_DIMS: usize = 4096;

/// 哪一列。两张表同一套机制，名字不同而已
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// `chunks.embedding`：文档分块，会无界增长的那张
    Chunks,
    /// `entities.profile_embedding`：实体画像，类型消解按主语逐个扫它（#514）
    EntityProfiles,
    /// `name_vectors.embedding`：名字字符串的向量，召回的第二条通道（0041 第 2 刀）
    NameVectors,
}

impl Target {
    pub fn table(self) -> &'static str {
        match self {
            Target::Chunks => "chunks",
            Target::EntityProfiles => "entities",
            Target::NameVectors => "name_vectors",
        }
    }

    pub fn column(self) -> &'static str {
        match self {
            Target::Chunks => "embedding",
            Target::EntityProfiles => "profile_embedding",
            Target::NameVectors => "embedding",
        }
    }

    /// 任务载荷里的名字
    pub fn key(self) -> &'static str {
        self.table()
    }

    pub fn parse(key: &str) -> Option<Self> {
        match key {
            "chunks" => Some(Target::Chunks),
            "entities" => Some(Target::EntityProfiles),
            "name_vectors" => Some(Target::NameVectors),
            _ => None,
        }
    }
}

/// 索引名：`chunks_embedding_hnsw_1024`
pub fn index_name(target: Target, dims: usize) -> String {
    format!("{}_{}_hnsw_{dims}", target.table(), target.column())
}

/// 部分索引的谓词；查询里要原样出现（规矩 1）
pub fn same_dims(column: &str, dims: usize) -> String {
    format!("vector_dims({column}) = {dims}")
}

/// 余弦距离（规矩 2）。OB 没有 `<=>`，也不认 `CAST(x AS VECTOR(N))`，只有
/// `cosine_distance(col, ?)` 这一种写法；查询向量按 `'[1,2,3]'` 字符串字面量绑。
/// 每出现一次要绑一次向量——`?` 是位置参数，不能像 `$n` 那样复用
pub fn distance(column: &str) -> String {
    format!("cosine_distance({column}, ?)")
}

/// 近邻查询的外层次序（#652）。里层照规矩 2 写 `ORDER BY {distance} LIMIT n` 让索引
/// 接住，套进 `MATERIALIZED` 的 CTE（列名 `distance`、`id`），外层再按这个排：
/// - `relaxed_order` 下索引回的次序只是大致按距离，外层补一次真排序
/// - 距离并列时两种计划各排各的（一模一样的两条向量，精确路径和 HNSW 居首不同），id 定下来
/// - `+ 0` 不能省：没有它规划器认 CTE 的次序为已排（`Presorted Key: distance`），
///   只在并列的组里排 id，乱序的那部分原样漏出去
pub const RESORT: &str = "distance + 0, id";

/// 索引现在的状态：`None` 没有；`Some(true)` 有。OB 的向量索引没有「建到一半
/// 留下的无效索引」这种东西（建完才可见），所以没有 `Some(false)`
pub async fn status(pool: &MySqlPool, target: Target, dims: usize) -> AppResult<Option<bool>> {
    status_on(pool, target, dims).await
}

async fn status_on<'a>(
    executor: impl Executor<'a, Database = MySql>,
    target: Target,
    _dims: usize,
) -> AppResult<Option<bool>> {
    // OB 不把向量索引的列行写进 `information_schema.statistics`（那里只有它
    // 内部辅助表的行），`Index_type = 'VECTOR'` 那条只在 `SHOW INDEX` 里。
    // 名字里的维度只是个标签，一列一条索引才是 OB 的约束，所以按列认。
    let present = !vector_indexes(executor, target).await?.is_empty();
    Ok(if present { Some(true) } else { None })
}

/// 这一列上现有的向量索引名（正常至多一条）
async fn vector_indexes<'a>(
    executor: impl Executor<'a, Database = MySql>,
    target: Target,
) -> AppResult<Vec<String>> {
    use sqlx::Row;
    let rows = sqlx::query(&format!("SHOW INDEX FROM {}", target.table()))
        .fetch_all(executor)
        .await?;
    let mut names: Vec<String> = Vec::new();
    for row in rows {
        let is_vector = row
            .try_get::<String, _>("Index_type")
            .is_ok_and(|k| k.eq_ignore_ascii_case("VECTOR"));
        let on_column = row
            .try_get::<String, _>("Column_name")
            .is_ok_and(|c| c == target.column());
        if is_vector && on_column {
            if let Ok(name) = row.try_get::<String, _>("Key_name") {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    Ok(names)
}

/// 进程里记住的「已经在了」的索引：往后每次写入只是一次查找
fn known() -> &'static Mutex<HashSet<String>> {
    static KNOWN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    KNOWN.get_or_init(|| Mutex::new(HashSet::new()))
}

fn remember(name: &str) {
    known().lock().unwrap().insert(name.to_string());
}

fn forget(name: &str) {
    known().lock().unwrap().remove(name);
}

fn is_known(name: &str) -> bool {
    known().lock().unwrap().contains(name)
}

/// 写下某个维度的向量时叫一声：索引不在就排一条建索引任务。
/// 返回 `Some(job id)` = 这一次排上了。
///
/// 索引在的话记在进程里，往后只是一次 HashSet 查找；不在的时候每次写入一次目录
/// 查询加一次「没排着才排」的插入——建索引那一两分钟里写入照常，代价可忽略。
/// 超过 [`MAX_DIMS`] 的维度什么都不排：建不了，查询走精确路径
pub async fn request(pool: &MySqlPool, target: Target, dims: usize) -> AppResult<Option<i64>> {
    if dims == 0 || dims > MAX_DIMS {
        return Ok(None);
    }
    let name = index_name(target, dims);
    if is_known(&name) {
        return Ok(None);
    }
    if status(pool, target, dims).await? == Some(true) {
        remember(&name);
        return Ok(None);
    }
    crate::jobs::enqueue_unless_queued(
        pool,
        JOB_KIND,
        serde_json::json!({ "table": target.key(), "dims": dims }),
    )
    .await
}

/// 一次 [`build`] 的结果
#[derive(Debug)]
pub struct Built {
    pub name: String,
    /// `false` = 本来就在
    pub created: bool,
    pub seconds: f64,
}

/// 用表的 owner 建。`owner_url` 是迁移身份的连接串，只在它跟运行身份分开时才有。
///
/// **建索引要的是表的所有权，授权顶替不了。** 部署按 `.env.example` 分开两个身份时，
/// 应用连库用的是受限角色 `utopia_app`，它在这里拿到的是 `must be owner of table`：
/// 任务失败三次，索引永远建不出来，每一次近邻查询都退回全表精确扫描。四万一千个名字
/// 向量的库上，消解给每个 mention 做的那一次查找要一分半到三分钟（#1120）。
///
/// 所以分开了身份就用迁移那个身份开一条连接，建完即关——跟启动时跑迁移是同一个做法，
/// 高权限连接不在运行期常驻。没分开时 `owner_url` 是 `None`，照旧用应用的池子
pub async fn build_as_owner(
    app: &MySqlPool,
    owner_url: Option<&str>,
    target: Target,
    dims: usize,
) -> AppResult<Built> {
    let Some(url) = owner_url else {
        return build(app, target, dims).await;
    };
    let owner = crate::db::options()
        .max_connections(1)
        .connect(url)
        .await?;
    let built = build(&owner, target, dims).await;
    owner.close().await;
    built
}

/// 任务本体。**事务外**、**串行**（同一列上第二条向量索引会被 OB 拒，进程内先排
/// 一次队，免得两个维度的任务同时认领时白建一遍）。OB 没有 CONCURRENTLY，也没有
/// 「建到一半留下的无效索引」：`CREATE VECTOR INDEX` 直接建在列上，一列只有一条，
/// 维度由列的 `VECTOR(N)` 定死，查询侧照旧用 [`same_dims`] 过滤。
pub async fn build(pool: &MySqlPool, target: Target, dims: usize) -> AppResult<Built> {
    if dims == 0 || dims > MAX_DIMS {
        return Err(AppError::Validation(format!(
            "{dims} dims: HNSW on vector holds up to {MAX_DIMS}"
        )));
    }
    let name = index_name(target, dims);
    let started = std::time::Instant::now();
    let _guard = build_lock().lock().await;
    let mut conn = pool.acquire().await?;
    // Reuse the held connection: acquiring another from a busy pool can
    // make builds wait for connections they are themselves holding.
    let existed = status_on(&mut *conn, target, dims).await?.unwrap_or(false);
    let outcome = async {
        if existed {
            return Ok::<bool, AppError>(false);
        }
        match conn
            .execute(
                format!(
                    "CREATE VECTOR INDEX {name} ON {table} ({col}) \
                     WITH (distance=cosine, type=hnsw)",
                    table = target.table(),
                    col = target.column(),
                )
                .as_str(),
            )
            .await
        {
            Ok(_) => Ok(true),
            // 这一列上已经有向量索引了（另一个进程刚建完，或者另一个维度的任务先到）：
            // OB 一列只容一条，建不成对读路径无所谓——查询照常走精确路径
            Err(e) if already_indexed(&e) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    .await;
    if outcome.is_ok() {
        remember(&name);
    }
    let created = outcome?;
    Ok(Built {
        name,
        created,
        seconds: started.elapsed().as_secs_f64(),
    })
}

/// OB 的 1235：`create vector index on column has vector index is not supported`
fn already_indexed(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(db) if db.message().contains("vector index"))
}

/// 删掉（测试与手工维护用；写路径不会走到这里）
pub async fn drop(pool: &MySqlPool, target: Target, dims: usize) -> AppResult<()> {
    let name = index_name(target, dims);
    let _guard = build_lock().lock().await;
    let mut conn = pool.acquire().await?;
    // OB 不认 `DROP INDEX IF EXISTS`，先看再删；名字以目录里实际那条为准
    for found in vector_indexes(&mut *conn, target).await? {
        conn.execute(
            format!("DROP INDEX {found} ON {table}", table = target.table()).as_str(),
        )
        .await?;
    }
    forget(&name);
    Ok(())
}

/// 进程内建索引互斥的把手（测试验证「删要等建」用；生产路径 build/drop 自己拿）
#[doc(hidden)]
pub fn build_mutex() -> &'static tokio::sync::Mutex<()> {
    build_lock()
}

/// 读路径的会话设置。OB 上没有 pgvector 的 `hnsw.*` 参数，`SET LOCAL` 也没有
/// 事务级版本，所以这里什么都不设——见模块注释的规矩 3
pub async fn relaxed_order(_pool: &MySqlPool, _tx: &mut Transaction<'_, MySql>) -> AppResult<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_name_carries_table_column_and_dims() {
        assert_eq!(
            index_name(Target::Chunks, 1024),
            "chunks_embedding_hnsw_1024"
        );
        assert_eq!(
            index_name(Target::EntityProfiles, 768),
            "entities_profile_embedding_hnsw_768"
        );
    }

    #[test]
    fn the_sql_writes_the_dimension_as_a_literal() {
        assert_eq!(
            same_dims("c.embedding", 1024),
            "vector_dims(c.embedding) = 1024"
        );
        assert_eq!(distance("c.embedding"), "cosine_distance(c.embedding, ?)");
    }

    #[test]
    fn a_target_round_trips_through_the_payload() {
        for t in [Target::Chunks, Target::EntityProfiles] {
            assert_eq!(Target::parse(t.key()), Some(t));
        }
        assert_eq!(Target::parse("documents"), None);
    }
}