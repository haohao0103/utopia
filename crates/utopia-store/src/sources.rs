//! 摄入来源仓储："来源即文件夹"——source 是容器，挂着它摄入的文档，可定时同步。

use chrono::{DateTime, Utc};
use sqlx::{MySqlPool, MySql, Transaction};
use utopia_core::models::{Role, Source, SourceKind, SourceView, SyncRun, SOURCE_SECRET_KEYS};
use utopia_core::{secrets, AppError, AppResult};
use uuid::Uuid;

/// folder = 纯容器（上传/拖拽入内，无同步语义）；url/rss = 拉取型；api = 推送型。
/// 本机目录监听（watch_folder）已否决——自部署用户看不到服务器磁盘；
/// 对象存储 / WebDAV / Notion 是它的替代形态（0013）。
/// custom = 自定义拉取器：任何实现 Utopia ingest 接口的 URL（返回 items JSON）即可定时摄取。
/// github_issues / gitlab_issues / jira_issues = 工单：一张工单连同它的状态变更史成为一篇文档。
///
/// 种类的清单**不在这里写**：`SourceKind`（utopia-core）一个枚举出全部——创建的白名单、
/// 同步的分派、前端的下拉框（有测试对表）。从前这里有一张手写的 `KINDS`，五种连接器
/// 加了同步却没进这张表，界面上选得到、建不出来（#247）
pub fn creatable_kinds() -> Vec<&'static str> {
    SourceKind::creatable().map(|k| k.as_str()).collect()
}

/// 校验并规范化标准 5 段 cron 表达式（内部用 cron crate 的 6 段：补秒位）。
pub fn validate_cron(expr: &str) -> AppResult<String> {
    let mut fields: Vec<String> = expr.split_whitespace().map(str::to_string).collect();
    if fields.len() != 5 {
        return Err(AppError::invalid_detail(
            "bad_cron_fields",
            "Cron expression must have 5 fields (minute hour day month weekday)",
            format!("got {}", fields.len()),
        ));
    }
    if let Some(names) = weekday_names(&fields[4]) {
        fields[4] = names;
    }
    let normalized = fields.join(" ");
    use std::str::FromStr;
    cron::Schedule::from_str(&format!("0 {normalized}")).map_err(|e| {
        AppError::invalid_detail("bad_cron", "Invalid cron expression", e.to_string())
    })?;
    Ok(normalized)
}

/// 星期那一段的数字按标准 cron 读（0–7，0 与 7 都是周日），存成名字。
///
/// cron crate 的数字星期是 Quartz 那一套，1 是周日：照 Advanced 旁边链着的 crontab.guru
/// 写 `1-5`，同步落在周日到周四，`0` 则被当成越界拒掉。名字两边读法一样，存下来的
/// 表达式也就没有歧义。没有数字、或读不懂的写法原样交给 cron crate 去校验
fn weekday_names(field: &str) -> Option<String> {
    if !field.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut days = [false; 7];
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse::<usize>().ok().filter(|s| *s > 0)?),
            None => (part, 1),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (0, 6),
            Some((from, to)) => (from.parse().ok()?, to.parse().ok()?),
            None => {
                let day = range.parse().ok()?;
                (day, day)
            }
        };
        if from > to || to > 7 {
            return None;
        }
        for day in (from..=to).step_by(step) {
            days[day % 7] = true;
        }
    }
    let names = [1, 2, 3, 4, 5, 6, 0]
        .into_iter()
        .filter(|d| days[*d])
        .map(|d| ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][d]);
    Some(names.collect::<Vec<_>>().join(","))
}

pub const RSS_CONTENT_MODE_KEY: &str = "content_mode";
pub const RSS_FULL_CONTENT_MODE: &str = "full_new_items";

/// RSS mode is deliberately a small enum in the persisted source config. Old
/// rows without the key retain the legacy feed behavior.
pub fn rss_content_mode(config: &serde_json::Value) -> AppResult<&'static str> {
    let Some(value) = config.get(RSS_CONTENT_MODE_KEY) else {
        return Ok("feed");
    };
    let Some(value) = value.as_str() else {
        return Err(AppError::invalid(
            "rss_content_mode_invalid",
            "RSS content_mode must be feed or full_new_items",
        ));
    };
    match value {
        "feed" => Ok("feed"),
        RSS_FULL_CONTENT_MODE => Ok(RSS_FULL_CONTENT_MODE),
        _ => Err(AppError::invalid(
            "rss_content_mode_invalid",
            "RSS content_mode must be feed or full_new_items",
        )),
    }
}

pub fn rss_full_content_enabled(kind: &str, config: &serde_json::Value) -> AppResult<bool> {
    if SourceKind::parse(kind) != Some(SourceKind::Rss) {
        return Ok(false);
    }
    Ok(rss_content_mode(config)? == RSS_FULL_CONTENT_MODE)
}

/// cron 的下一次触发时刻（服务器本地时区）。
fn cron_next_after(expr: &str, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
    use std::str::FromStr;
    // 改成存名字之前保存的来源，表达式里还是数字星期：同样按标准 cron 读，
    // 不然存着 `1-5` 的来源照旧周日到周四同步
    let mut fields: Vec<&str> = expr.split_whitespace().collect();
    let names = fields.get(4).copied().and_then(weekday_names);
    if let Some(names) = &names {
        fields[4] = names;
    }
    let schedule = cron::Schedule::from_str(&format!("0 {}", fields.join(" "))).ok()?;
    let local_after = after.with_timezone(&chrono::Local);
    schedule
        .after(&local_after)
        .next()
        .map(|t| t.with_timezone(&Utc))
}

pub async fn list(pool: &MySqlPool, kb_id: Uuid) -> AppResult<Vec<SourceView>> {
    // config 剔掉凭据：列表给 Viewer 看，哪一种连接器的密钥都不下发。
    // 键在 `SOURCE_SECRET_KEYS` 一张表上——从前这里只减 `auth_header`，五种连接器
    // 的密钥就这么漏出去的（#246）
    // 外层别名不能与 ENTRY_SELECT 的来源别名重名；来源和当前代谓词必须留在投影内部，
    // 否则 PostgreSQL 会先计算部署中的全部 observation，再丢弃与当前来源无关的行。
    // OB 没有 jsonb 的 `-`：剔键改成 JSON_REMOVE，路径按同一张表逐个拼出来
    let secret_paths = SOURCE_SECRET_KEYS
        .iter()
        .map(|key| format!("'$.\"{key}\"'"))
        .collect::<Vec<_>>()
        .join(", ");
    let rows: Vec<SourceView> = sqlx::query_as(&format!(
        "SELECT listed_source.id, listed_source.kind, listed_source.name,
                JSON_REMOVE(listed_source.config, {secret_paths}) AS config, listed_source.icon,
                listed_source.sync_interval_minutes, listed_source.sync_cron,
                listed_source.last_sync_at, listed_source.last_sync_status,
                listed_source.last_sync_error, listed_source.last_sync_added,
                listed_source.sync_checkpoint,
                (SELECT count(*) FROM documents d
                 WHERE d.source_id = listed_source.id AND d.deleted_at IS NULL) AS doc_count,
                (SELECT count(*) FROM documents d
                 WHERE d.source_id = listed_source.id AND d.missing_since IS NOT NULL
                   AND d.deleted_at IS NULL) AS missing_count,
                -- 整块出去，不是八个平铺的列（0026 / #417）。**不是 RSS 的来源
                -- 这一格就是 NULL**：从前「不适用」在 state 上写作 NULL、在五个
                -- 计数上写作 0，同一件事两套说法，而 `queued_count: 0` 读起来
                -- 像「队列空着」。计数在块里仍然 COALESCE 成 0——这时候它真是
                -- 「这一档现在没有」，不是「不适用」。
                CASE WHEN listed_source.kind = 'rss' THEN JSON_OBJECT(
                    'state', CASE
                        WHEN NOT ((CAST(JSON_UNQUOTE(JSON_EXTRACT(listed_source.config, '$.content_mode')) AS CHAR) COLLATE utf8mb4_0900_as_cs)
                                  <=> 'full_new_items')
                            THEN 'disabled'
                        WHEN listed_source.rss_baselined_at IS NULL THEN 'pending'
                        ELSE 'active' END,
                    'pending', COALESCE(hydration.pending, 0),
                    'queued', COALESCE(hydration.queued, 0),
                    'retrying', COALESCE(hydration.retrying, 0),
                    'complete', COALESCE(hydration.complete, 0),
                    'terminal', COALESCE(hydration.terminal, 0)
                ) END AS rss_full_content
         FROM sources listed_source
         LEFT JOIN LATERAL (
             SELECT
                 CAST(count(CASE WHEN projected.state = 'baseline' THEN 1 END) AS SIGNED) AS baseline_count,
                 count(CASE WHEN projected.state = 'pending' THEN 1 END) AS pending,
                 count(CASE WHEN projected.state IN ('queued', 'hydrating') THEN 1 END) AS queued,
                 count(CASE WHEN projected.state = 'retry_wait' THEN 1 END) AS retrying,
                 count(CASE WHEN projected.state = 'complete' THEN 1 END) AS complete,
                 count(CASE WHEN projected.state IN ('terminal', 'deleted', 'superseded') THEN 1 END) AS terminal
             FROM (
                 {}
                 WHERE listed_source.kind = 'rss'
                   AND e.source_id = listed_source.id
                   AND e.activation_generation = listed_source.rss_generation
             ) projected
         ) hydration ON listed_source.kind = 'rss'
         WHERE listed_source.kb_id = ? ORDER BY listed_source.created_at",
        crate::rss_full_content::ENTRY_SELECT
    ))
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// 出库即开封：配置里的凭据键与推送密钥在库里是封印的（`utopia_core::secrets`）。
/// 任何返回 `Source` 的查询都从这里过——`list` 不用，它在 SQL 里就把凭据键剔了
fn opened(mut s: Source) -> AppResult<Source> {
    secrets::open_json_keys(&mut s.config, SOURCE_SECRET_KEYS).map_err(AppError::Other)?;
    s.ingest_token = secrets::open_opt(s.ingest_token.as_deref()).map_err(AppError::Other)?;
    Ok(s)
}

pub async fn get(pool: &MySqlPool, id: Uuid) -> AppResult<Source> {
    let row: Option<Source> = sqlx::query_as("SELECT * FROM sources WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    opened(row.ok_or(AppError::NotFound)?)
}

#[allow(clippy::too_many_arguments)]
pub async fn create(
    pool: &MySqlPool,
    kb_id: Uuid,
    kind: &str,
    name: &str,
    config: &serde_json::Value,
    icon: Option<&str>,
    sync_interval_minutes: Option<i32>,
    sync_cron: Option<&str>,
) -> AppResult<Source> {
    if !SourceKind::parse(kind).is_some_and(|k| k.creatable_by_hand()) {
        return Err(AppError::Validation(format!(
            "kind must be one of: {}",
            creatable_kinds().join(", ")
        )));
    }
    if name.trim().is_empty() {
        return Err(AppError::invalid(
            "source_name_required",
            "Source name is required",
        ));
    }
    // 互斥：cron 优先（UI 只会传其一）
    let cron_norm = sync_cron.map(validate_cron).transpose()?;
    let interval = if cron_norm.is_some() {
        None
    } else {
        sync_interval_minutes
    };
    // serde 缺省的 Value::Null 会以 jsonb null 落库，前端读 config.x 直接炸——规范化为空对象
    let mut config = if config.is_null() {
        serde_json::json!({})
    } else {
        config.clone()
    };
    secrets::seal_json_keys(&mut config, SOURCE_SECRET_KEYS);
    let full_content = rss_full_content_enabled(kind, &config)?;
    let source_id = Uuid::now_v7();
    let mut tx = pool.begin().await?;
    // OB 没有 RETURNING：id 是客户端生成的，写完按主键回查
    sqlx::query(
        "INSERT INTO sources (id, kb_id, kind, name, config, icon, sync_interval_minutes, sync_cron)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(source_id)
    .bind(kb_id)
    .bind(kind)
    .bind(name.trim())
    .bind(config)
    .bind(icon)
    .bind(interval)
    .bind(cron_norm)
    .execute(&mut *tx)
    .await?;
    let source: Source = sqlx::query_as("SELECT * FROM sources WHERE id = ?")
        .bind(source_id)
        .fetch_one(&mut *tx)
        .await?;
    if full_content {
        crate::rss_full_content::initialize_source(&mut tx, source.id).await?;
    }
    tx.commit().await?;
    opened(source)
}

/// 设置 api 来源的推送密钥（创建 / 轮换时）。
pub async fn set_ingest_token(pool: &MySqlPool, source_id: Uuid, token: &str) -> AppResult<()> {
    let res = sqlx::query("UPDATE sources SET ingest_token = ? WHERE id = ?")
        .bind(secrets::seal(token)).bind(source_id)
        .execute(pool)
        .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// 更新调度：interval 与 cron 互斥，任一被显式设置时都会覆盖两者。
fn rss_feed_url(config: &serde_json::Value) -> Option<&str> {
    config
        .get("feed_url")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

#[allow(clippy::too_many_arguments)]
pub async fn update(
    pool: &MySqlPool,
    id: Uuid,
    name: Option<&str>,
    config: Option<&serde_json::Value>,
    icon: Option<&str>,
    schedule: Option<(Option<i32>, Option<String>)>,
) -> AppResult<Source> {
    let schedule = match schedule {
        Some((interval, cron)) => {
            let cron_norm = cron.as_deref().map(validate_cron).transpose()?;
            let interval = if cron_norm.is_some() { None } else { interval };
            Some((interval, cron_norm))
        }
        None => None,
    };

    let mut tx = pool.begin().await?;
    let previous: Source = sqlx::query_as("SELECT * FROM sources WHERE id = ? FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut next_config = config
        .map(|value| {
            if value.is_null() {
                serde_json::json!({})
            } else {
                value.clone()
            }
        })
        .unwrap_or_else(|| previous.config.clone());
    secrets::seal_json_keys(&mut next_config, SOURCE_SECRET_KEYS);
    let old_full = rss_full_content_enabled(&previous.kind, &previous.config)?;
    let new_full = rss_full_content_enabled(&previous.kind, &next_config)?;
    let feed_url_changed = previous.kind == "rss"
        && old_full
        && new_full
        && rss_feed_url(&previous.config) != rss_feed_url(&next_config);
    // gitlab_issues 换了项目、或打开了合并请求：checkpoint 之前的那些工单从没读过，而增量只问
    // 它之后的。清掉它，下一轮从头读；没变的工单靠去重不记新版本（0072）。关掉合并请求不用重读
    let merge_requests =
        |config: &serde_json::Value| config["include_merge_requests"].as_bool().unwrap_or(false);
    let reread = previous.kind == "gitlab_issues"
        && (previous.config["project"].as_str().map(str::trim)
            != next_config["project"].as_str().map(str::trim)
            || (!merge_requests(&previous.config) && merge_requests(&next_config)));
    // OB 没有 RETURNING：UPDATE 与回查在同一个事务里（tx 是调用方已经开好的）
    sqlx::query(
        "UPDATE sources SET
            name = COALESCE(?, name),
            config = COALESCE(?, config),
            icon = COALESCE(?, icon),
            sync_interval_minutes = CASE WHEN ? THEN ? ELSE sync_interval_minutes END,
            sync_cron = CASE WHEN ? THEN ? ELSE sync_cron END,
            sync_checkpoint = CASE WHEN ? THEN NULL ELSE sync_checkpoint END
         WHERE id = ?",
    )
    .bind(name)
    .bind(Some(next_config))
    .bind(icon)
    .bind(schedule.is_some())
    .bind(schedule.as_ref().and_then(|(i, _)| *i))
    .bind(schedule.is_some())
    .bind(schedule.as_ref().and_then(|(_, c)| c.clone()))
    .bind(reread)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let source: Source = sqlx::query_as("SELECT * FROM sources WHERE id = ?")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if reread {
        // 正在跑的那一轮是按旧配置列的，它要写下的 checkpoint 不作数。checkpoint 本来就空着时
        // （第一轮），上面的清空挡不住它：空对空，`finish_timestamp_sync` 照样提交。把那一轮
        // 记成失败，它只认 running 的轮次，于是 checkpoint 跟着一起回滚
        sqlx::query(
            "UPDATE source_sync_runs SET finished_at = now(6), status = 'failed', error = ?
             WHERE source_id = ? AND status = 'running'",
        )
        .bind("Source configuration changed during sync").bind(id)
        .execute(&mut *tx)
        .await?;
    }

    if (!old_full && new_full) || feed_url_changed {
        crate::rss_full_content::enable_source(&mut tx, id).await?;
    }
    if !previous.names_are_identities() && source.names_are_identities() {
        crate::name_vectors::drop_for_source(&mut tx, id).await?;
    }
    tx.commit().await?;
    opened(source)
}

/// 只动配置里的几个键：`set` 里的写进去（密钥照样封印），`remove` 里的删掉，别的键原样。
/// 一条语句完成，不先读后写——两个请求同时改不同的键时，谁也不会把对方刚写的盖掉
pub async fn patch_config(
    pool: &MySqlPool,
    id: Uuid,
    set: &serde_json::Value,
    remove: &[&str],
) -> AppResult<Source> {
    let mut set = set.clone();
    secrets::seal_json_keys(&mut set, SOURCE_SECRET_KEYS);
    // OB 没有 RETURNING、没有 jsonb 的 `-` 与 `||`：删键用 JSON_REMOVE、写键用 JSON_SET。
    // 仍然是一条语句完成，不先读后写——两个请求同时改不同的键时，谁也不会把对方刚写的盖掉。
    // 用 JSON_SET 而不是 JSON_MERGE_PATCH：后者会把值为 null 的键删掉，jsonb `||` 是留着的
    let path = |key: &str| {
        format!(
            "'$.\"{}\"'",
            key.replace('\\', "\\\\").replace('"', "\\\"").replace('\'', "''")
        )
    };
    let mut expr = "CASE WHEN JSON_TYPE(config) = 'OBJECT' THEN config ELSE JSON_OBJECT() END"
        .to_string();
    if !remove.is_empty() {
        let paths = remove.iter().map(|k| path(k)).collect::<Vec<_>>().join(", ");
        expr = format!("JSON_REMOVE({expr}, {paths})");
    }
    let mut values: Vec<&serde_json::Value> = Vec::new();
    if let Some(map) = set.as_object() {
        if !map.is_empty() {
            // 值必须 CAST 成 JSON 再进 JSON_SET：sqlx 把 `serde_json::Value` 编成**字符串**
            // 参数，而 JSON_SET 的值参数是字符串时，MySQL / OB 会把它当 JSON 字符串存进去
            // ——对象变成 `"{\"a\":1}"` 这种二次编码。PG 的 jsonb_set 吃的是 jsonb，没有这层。
            let assigns = map
                .keys()
                .map(|k| format!("{}, CAST(? AS JSON)", path(k)))
                .collect::<Vec<_>>()
                .join(", ");
            expr = format!("JSON_SET({expr}, {assigns})");
            values.extend(map.values());
        }
    }
    let update_sql = format!("UPDATE sources SET config = {expr} WHERE id = ?");
    let mut q = sqlx::query(&update_sql);
    for value in values {
        q = q.bind(value);
    }
    q.bind(id).execute(pool).await?;
    // 不用 rows_affected 判断存不存在：配置没变时 OB 记 0 行受影响的更新，会被误读成 NotFound
    let source = sqlx::query_as("SELECT * FROM sources WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)?;
    opened(source)
}

/// 删除来源；其文档保留（source_id 置 NULL，落回 Uploads 组）。
pub async fn delete(pool: &MySqlPool, id: Uuid) -> AppResult<()> {
    let res = sqlx::query("DELETE FROM sources WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// 到期待同步的来源（调度器每分钟扫）。
/// interval 型在 SQL 里判定；cron 型取回 Rust 侧求下一次触发时刻再过滤。
pub async fn due_sources(pool: &MySqlPool) -> AppResult<Vec<Source>> {
    let rows: Vec<Source> = sqlx::query_as(
        "SELECT * FROM sources
         WHERE last_sync_status NOT IN ('queued', 'running')
           AND ((sync_interval_minutes IS NOT NULL
                 AND (last_sync_at IS NULL
                      OR last_sync_at + INTERVAL sync_interval_minutes MINUTE <= now(6)))
                OR sync_cron IS NOT NULL)",
    )
    .fetch_all(pool)
    .await?;

    let now = chrono::Utc::now();
    let rows = rows
        .into_iter()
        .map(opened)
        .collect::<AppResult<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|s| match &s.sync_cron {
            None => true, // interval 型已在 SQL 判定
            Some(expr) => {
                // 基准取上次同步时刻（没同步过取创建时刻）：错过的触发点在下一轮扫描补上
                let anchor = s.last_sync_at.unwrap_or(s.created_at);
                cron_next_after(expr, anchor).is_some_and(|next| next <= now)
            }
        })
        .collect())
}

/// 状态、任务和 worker 通知一起提交；已在队列/运行中则返回 false。
pub async fn enqueue_sync(pool: &MySqlPool, id: Uuid) -> AppResult<bool> {
    enqueue_sync_with_ack(pool, id, false).await
}

/// 与 enqueue_sync 相同，但把批量删除确认带进同步任务载荷（0077 Cut 1.1）。
/// 只有 editor 及以上能通过 API 传入；任务执行侧按载荷决定是否放行超阈值的删除。
pub async fn enqueue_sync_with_ack(
    pool: &MySqlPool,
    id: Uuid,
    acknowledge_bulk_delete: bool,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let queued = mark_queued_tx(&mut tx, id).await?;
    if queued {
        crate::jobs::enqueue_with_max_attempts_tx(
            &mut tx,
            "sync_source",
            serde_json::json!({
                "source_id": id,
                "acknowledge_bulk_delete": acknowledge_bulk_delete
            }),
            3,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(queued)
}

/// 换了 Drive 文件夹，即使旧同步正在运行，也要再排一次读取新配置。
/// 配置由调用方先保存；这里只保证状态和后续任务一起提交。
pub async fn enqueue_sync_after_config_change(pool: &MySqlPool, id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    mark_queued_tx(&mut tx, id).await?;
    crate::jobs::enqueue_with_max_attempts_tx(
        &mut tx,
        "sync_source",
        serde_json::json!({ "source_id": id }),
        3,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn mark_queued_tx(tx: &mut Transaction<'_, MySql>, id: Uuid) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE sources SET last_sync_status = 'queued'
         WHERE id = ? AND last_sync_status NOT IN ('queued', 'running')",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn mark_running(pool: &MySqlPool, id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE sources SET last_sync_status = 'running' WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// 一次同步收尾。失败时记一条告警，成功时什么都不做——
/// **"现在好了没有"不是告警中心该回答的问题**，来源页面上就写着。
///
/// 返回值是"记了没有"，调用方据此决定要不要推事件。
pub async fn finish_sync(
    pool: &MySqlPool,
    id: Uuid,
    error: Option<&str>,
    added: i32,
) -> AppResult<bool> {
    // OB 没有 RETURNING：UPDATE 与回查在同一个事务里
    let mut tx = pool.begin().await?;
    let res = sqlx::query(
        "UPDATE sources SET last_sync_status = ?, last_sync_error = ?,
                last_sync_added = ?, last_sync_at = now(6)
         WHERE id = ?",
    )
    .bind(if error.is_some() { "failed" } else { "ok" })
    .bind(error)
    .bind(added)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(false);
    }
    let row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT kb_id, name FROM sources WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    tx.commit().await?;
    let Some((kb_id, name)) = row else {
        return Ok(false);
    };
    let Some(msg) = error else {
        return Ok(false);
    };
    crate::alerts::raise(
        pool,
        crate::alerts::NewAlert {
            kb_id: Some(kb_id),
            severity: "error",
            kind: crate::alerts::kind::SOURCE_SYNC_FAILED,
            // 内容类给 editor，不只给 admin：管理员需要知道该修连接了，
            // 但**配这个源的人**更需要知道你的东西没进来
            min_role: Role::Editor,
            subject_type: Some("source"),
            subject_id: Some(id),
            // 名字存一份：源被删之后 subject_id 解析不出名字，而告警该留得住
            detail: serde_json::json!({ "name": name, "error": msg }),
        },
    )
    .await?;
    Ok(true)
}

/// 记录同步时刻（避免调度器在长同步过程中重复触发后又立刻到期）。
pub async fn touch_sync_time(pool: &MySqlPool, id: Uuid, at: DateTime<Utc>) -> AppResult<()> {
    sqlx::query("UPDATE sources SET last_sync_at = ? WHERE id = ?")
        .bind(at).bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 同步运行记录（渠道审计历史）
// ---------------------------------------------------------------------------

/// 工单来源的进度独立于只保留 50 条的审计历史；NULL 也不能回退到旧的 ok 行。
pub async fn sync_checkpoint(pool: &MySqlPool, source_id: Uuid) -> AppResult<Option<DateTime<Utc>>> {
    sqlx::query_scalar("SELECT sync_checkpoint FROM sources WHERE id = ?")
        .bind(source_id)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)
}

/// 记成 failed，**但不发告警**。
///
/// 一轮触顶不是连接坏了：它没读完，而下一轮会从游标那儿接着读（0072）。
/// `finish_sync` 把「记状态」和「发告警」绑在一起，于是每触顶一次就发一个
/// source.sync_failed 告警——同一个来源天天报同一件事（#1212）。
pub async fn finish_sync_quiet(
    pool: &MySqlPool,
    id: Uuid,
    error: &str,
    added: i32,
) -> AppResult<bool> {
    // OB 没有 RETURNING：UPDATE 与回查在同一个事务里
    let mut tx = pool.begin().await?;
    let res = sqlx::query(
        "UPDATE sources SET last_sync_status = 'failed', last_sync_error = ?,
                last_sync_added = ?, last_sync_at = now(6)
         WHERE id = ?",
    )
    .bind(error)
    .bind(added)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(false);
    }
    let row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT kb_id, name FROM sources WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(row.is_some())
}

/// 完整时间戳组的进度与成功记录一起提交，任一写入失败都保留旧游标。
///
/// **两类来源用同一列，取的值不同**：
///
/// - 工单来源（GitHub / Jira）：游标是**消费到的更新时刻**，且那一刻的整组都读完了
///   （ADR 0072）。下一轮的下界就是它。
/// - custom：端点一次把整个窗口给全了，游标是**这一轮开始的时刻**——推进到它而不是
///   推进到现在，运行期间到达的改动才留在下一轮的窗口里（ADR 0072 的 Custom 一节）。
///
/// 两者对读端点都是同一句话：**下一轮的下界**。
pub async fn finish_timestamp_sync(
    pool: &MySqlPool,
    run_id: Uuid,
    source_id: Uuid,
    previous_checkpoint: Option<DateTime<Utc>>,
    checkpoint: Option<DateTime<Utc>>,
    created_docs: i32,
    updated_docs: i32,
) -> AppResult<()> {
    if checkpoint < previous_checkpoint {
        return Err(AppError::Validation(
            "Source checkpoint cannot move backwards".into(),
        ));
    }
    let mut tx = pool.begin().await?;
    // CAS 的旧值必须 CAST 成 DATETIME(6)：列是 datetime(6)，而 OB 的 CAST(x AS DATETIME)
    // 会把小数秒截掉（实测 `2024-01-01 10:00:00.123456` → `10:00:00`），于是 `<=>` 永远
    // 对不上，previous_checkpoint 非空时整条更新落空、游标永远推不动。
    let source = sqlx::query(
        "UPDATE sources SET sync_checkpoint = ?, last_sync_status = 'ok',
                last_sync_error = NULL, last_sync_added = ?, last_sync_at = now(6)
         WHERE id = ? AND kind IN ('github_issues', 'gitlab_issues', 'jira_issues', 'custom')
           AND (sync_checkpoint <=> CAST(? AS DATETIME(6)))",
    )
    .bind(checkpoint).bind(created_docs + updated_docs).bind(source_id).bind(previous_checkpoint)
    .execute(&mut *tx)
    .await?;
    if source.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "Source checkpoint changed during sync".into(),
        ));
    }
    let run = sqlx::query(
        "UPDATE source_sync_runs SET finished_at = now(6), status = 'ok', error = NULL,
                created_docs = ?, updated_docs = ?
         WHERE id = ? AND source_id = ? AND status = 'running'",
    )
    .bind(created_docs).bind(updated_docs).bind(run_id).bind(source_id)
    .execute(&mut *tx)
    .await?;
    if run.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "Source sync run is no longer running".into(),
        ));
    }
    sqlx::query(
        "DELETE FROM source_sync_runs WHERE source_id = ? AND id NOT IN
         (SELECT id FROM source_sync_runs WHERE source_id = ?
          ORDER BY started_at DESC LIMIT 50)",
    )
    .bind((source_id).clone()).bind((source_id).clone())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn start_run(pool: &MySqlPool, source_id: Uuid) -> AppResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO source_sync_runs (id, source_id) VALUES (?, ?)")
        .bind(id)
        .bind(source_id)
        .execute(pool)
        .await?;
    Ok(id)
}

pub async fn finish_run(
    pool: &MySqlPool,
    run_id: Uuid,
    source_id: Uuid,
    error: Option<&str>,
    created_docs: i32,
    updated_docs: i32,
) -> AppResult<()> {
    finish_run_detailed(
        pool,
        run_id,
        source_id,
        error,
        created_docs,
        updated_docs,
        None,
    )
    .await
}

/// 带分类计数的同步收尾（0077）：summary 写入 source_sync_runs，不改变既有调用方语义。
pub async fn finish_run_detailed(
    pool: &MySqlPool,
    run_id: Uuid,
    source_id: Uuid,
    error: Option<&str>,
    created_docs: i32,
    updated_docs: i32,
    summary: Option<&serde_json::Value>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE source_sync_runs SET finished_at = now(6), status = ?, error = ?,
                created_docs = ?, updated_docs = ?,
                summary = CASE WHEN ? IS NULL THEN summary ELSE CAST(? AS JSON) END
         WHERE id = ?",
    )
    .bind(if error.is_some() { "failed" } else { "ok" })
    .bind(error)
    .bind(created_docs)
    .bind(updated_docs)
    .bind(summary.map(|v| v.to_string()))
    .bind(summary.map(|v| v.to_string()))
    .bind(run_id)
    .execute(pool)
    .await?;
    prune_runs(pool, source_id).await?;
    Ok(())
}

/// fail-safe 拒绝完成（0077 Cut 1.1）：本轮不改任何文档，运行记录记 refused。
pub async fn finish_run_refused(
    pool: &MySqlPool,
    run_id: Uuid,
    source_id: Uuid,
    reason: &str,
    summary: &serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE source_sync_runs SET finished_at = now(6), status = 'refused',
                error = ?, refused_reason = ?, summary = CAST(? AS JSON)
         WHERE id = ?",
    )
    .bind(reason)
    .bind(reason)
    .bind(summary.to_string())
    .bind(run_id)
    .execute(pool)
    .await?;
    prune_runs(pool, source_id).await?;
    Ok(())
}

async fn prune_runs(pool: &MySqlPool, source_id: Uuid) -> AppResult<()> {
    // 每来源只留最近 50 条
    sqlx::query(
        "DELETE FROM source_sync_runs WHERE source_id = ? AND id NOT IN
         (SELECT id FROM source_sync_runs WHERE source_id = ?
          ORDER BY started_at DESC LIMIT 50)",
    )
    .bind((source_id).clone()).bind((source_id).clone())
    .execute(pool)
    .await?;
    Ok(())
}

/// 拒绝完成时来源状态不冒充成功：保留 failed + 原因，但不发同步失败告警。
pub async fn finish_sync_refused_quiet(
    pool: &MySqlPool,
    id: Uuid,
    reason: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE sources SET last_sync_status = 'failed', last_sync_error = ?,
                last_sync_added = 0, last_sync_at = now(6)
         WHERE id = ?",
    )
    .bind(reason)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_runs(pool: &MySqlPool, source_id: Uuid, limit: i64) -> AppResult<Vec<SyncRun>> {
    let rows: Vec<SyncRun> = sqlx::query_as(
        "SELECT id, started_at, finished_at, status, created_docs, updated_docs, error,
                summary, refused_reason
         FROM source_sync_runs WHERE source_id = ?
         ORDER BY started_at DESC LIMIT ?",
    )
    .bind(source_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_validation() {
        assert_eq!(validate_cron("30 9 * * *").unwrap(), "30 9 * * *");
        assert_eq!(
            validate_cron("  0  9 * * Mon,Thu ").unwrap(),
            "0 9 * * Mon,Thu"
        );
        assert!(validate_cron("9 * * *").is_err()); // 4 段
        assert!(validate_cron("99 9 * * *").is_err()); // 分钟越界
        assert!(validate_cron("0 0 0 0 0 0").is_err()); // 6 段
    }

    #[test]
    fn cron_weekday_numbers_read_as_standard_cron() {
        // crontab.guru 的 1-5 是周一到周五；cron crate 的数字星期却从周日 = 1 数起
        assert_eq!(
            validate_cron("0 9 * * 1-5").unwrap(),
            "0 9 * * Mon,Tue,Wed,Thu,Fri"
        );
        assert_eq!(validate_cron("0 9 * * 0").unwrap(), "0 9 * * Sun");
        assert_eq!(validate_cron("0 9 * * 5-7").unwrap(), "0 9 * * Fri,Sat,Sun");
    }

    #[test]
    fn a_source_saved_with_weekday_numbers_runs_on_standard_cron_days() {
        use chrono::TimeZone;
        // 2026-10-31 是周六；`1-5` 的下一次是周一，不是周日
        let saturday = chrono::Local
            .with_ymd_and_hms(2026, 10, 31, 12, 0, 0)
            .unwrap()
            .with_timezone(&Utc);
        let monday = chrono::Local
            .with_ymd_and_hms(2026, 11, 2, 9, 0, 0)
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(cron_next_after("0 9 * * 1-5", saturday), Some(monday));
    }

    #[test]
    fn cron_next_computes() {
        let after = chrono::Utc::now();
        let next = cron_next_after("*/5 * * * *", after).unwrap();
        assert!(next > after);
        assert!((next - after).num_minutes() <= 5);
    }

    #[test]
    fn rss_content_mode_defaults_and_validates() {
        assert_eq!(rss_content_mode(&serde_json::json!({})).unwrap(), "feed");
        assert_eq!(
            rss_content_mode(&serde_json::json!({ "content_mode": "feed" })).unwrap(),
            "feed"
        );
        assert_eq!(
            rss_content_mode(&serde_json::json!({ "content_mode": "full_new_items" })).unwrap(),
            "full_new_items"
        );
        assert!(rss_content_mode(&serde_json::json!({ "content_mode": "all" })).is_err());
        assert!(rss_content_mode(&serde_json::json!({ "content_mode": true })).is_err());
        assert!(!rss_full_content_enabled(
            "url",
            &serde_json::json!({
                "content_mode": "full_new_items"
            })
        )
        .unwrap());
    }
}