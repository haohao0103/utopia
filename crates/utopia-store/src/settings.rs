use sqlx::MySqlPool;
use utopia_core::models::LlmSettings;
use utopia_core::{secrets, AppError, AppResult};
use uuid::Uuid;

/// 出库即开封：四把 API key 在库里是封印的（`utopia_core::secrets`）。
/// 任何返回 `LlmSettings` 的查询都从这里过
fn opened(mut s: LlmSettings) -> AppResult<LlmSettings> {
    s.chat_api_key = secrets::open_opt(s.chat_api_key.as_deref()).map_err(AppError::Other)?;
    s.embed_api_key = secrets::open_opt(s.embed_api_key.as_deref()).map_err(AppError::Other)?;
    s.ocr_api_key = secrets::open_opt(s.ocr_api_key.as_deref()).map_err(AppError::Other)?;
    s.transcribe_api_key =
        secrets::open_opt(s.transcribe_api_key.as_deref()).map_err(AppError::Other)?;
    Ok(s)
}

pub async fn get(pool: &MySqlPool, workspace_id: Uuid) -> AppResult<Option<LlmSettings>> {
    let row: Option<LlmSettings> =
        sqlx::query_as("SELECT * FROM llm_settings WHERE workspace_id = ?")
            .bind(workspace_id)
            .fetch_optional(pool)
            .await?;
    row.map(opened).transpose()
}

/// upsert；api_key 传 None 表示保留旧值（前端不回传密钥）。
#[allow(clippy::too_many_arguments)]
pub async fn upsert(
    pool: &MySqlPool,
    workspace_id: Uuid,
    chat_base_url: Option<&str>,
    chat_api_key: Option<&str>,
    chat_model: Option<&str>,
    embed_base_url: Option<&str>,
    embed_api_key: Option<&str>,
    embed_model: Option<&str>,
    embed_dim: Option<i32>,
) -> AppResult<LlmSettings> {
    // 入库即封印；None 仍是 None（保留旧值）
    let chat_api_key = secrets::seal_opt(chat_api_key);
    let embed_api_key = secrets::seal_opt(embed_api_key);
    // OB 没有 RETURNING，也没有 ON CONFLICT：workspace_id 是主键，upsert 换成
    // ON DUPLICATE KEY UPDATE。写与回查必须在同一个事务里，否则回查拿到的可能是
    // 别的事务刚覆盖的那一行
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO llm_settings
             (workspace_id, chat_base_url, chat_api_key, chat_model,
              embed_base_url, embed_api_key, embed_model, embed_dim, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, now(6))
         ON DUPLICATE KEY UPDATE
             chat_base_url  = VALUES(chat_base_url),
             chat_api_key   = COALESCE(VALUES(chat_api_key), llm_settings.chat_api_key),
             chat_model     = VALUES(chat_model),
             embed_base_url = VALUES(embed_base_url),
             embed_api_key  = COALESCE(VALUES(embed_api_key), llm_settings.embed_api_key),
             embed_model    = VALUES(embed_model),
             embed_dim      = VALUES(embed_dim),
             updated_at     = now(6)",
    )
    .bind(workspace_id)
    .bind(chat_base_url)
    .bind(chat_api_key)
    .bind(chat_model)
    .bind(embed_base_url)
    .bind(embed_api_key)
    .bind(embed_model)
    .bind(embed_dim)
    .execute(&mut *tx)
    .await?;
    let row: LlmSettings = sqlx::query_as("SELECT * FROM llm_settings WHERE workspace_id = ?")
        .bind(workspace_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    opened(row)
}

/// 对话模型的推理强度，单独改：它跟着对话模型那张卡走，但 `upsert` 的整体替换不认识它，
/// 老调用方不传也不该把它清掉。`None` = 清空（回到端点默认）
pub async fn set_chat_reasoning_effort(
    pool: &MySqlPool,
    workspace_id: Uuid,
    effort: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE llm_settings SET chat_reasoning_effort = ?, updated_at = now(6) WHERE workspace_id = ?",
    )
    .bind(effort).bind(workspace_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// 版面识别服务的设置，单独存：它在管理页上是自己的一张卡片，存它不该碰对话和嵌入那几列
/// （反过来也一样——`upsert` 不写这三列）。`api_key` 传 None 保留旧值；地址传 None = 关掉。
///
/// `provider` 是 `mineru` 或 `ark`（0065）。**换供应商时旧密钥不保留**：留空保留密钥是给
/// 「改地址、换后端」用的，把 MinerU 前面那层代理的密钥发给方舟不是任何人想要的。比较和写在
/// 同一条 SQL 里，两次保存并发也不会把旧密钥带过去
/// 老客户端不传 `provider`：已有设置保留供应商和未传的模型，新设置默认 MinerU。
pub async fn upsert_ocr(
    pool: &MySqlPool,
    workspace_id: Uuid,
    provider: Option<&str>,
    base_url: Option<&str>,
    api_key: Option<&str>,
    backend: Option<&str>,
    model: Option<&str>,
) -> AppResult<LlmSettings> {
    let api_key = secrets::seal_opt(api_key);
    // OB 没有 RETURNING / ON CONFLICT。provider 这个 ? 出现四次、model 两次，
    // 位置绑定要按出现顺序各绑一次
    //
    // **`ocr_api_key` 必须排在 `ocr_provider` 前面**：`ON DUPLICATE KEY UPDATE` 的赋值是
    // 从左到右算的，后面的表达式看到的是前面已经改过的列——`ocr_provider` 一旦先被写成
    // 新供应商，下面那个 CASE 再拿传入的供应商去比就永远相等，「换供应商留空＝清掉旧密钥」
    // 当场失效，方舟会拿着 MinerU 的密钥去请求。PG 的 `ON CONFLICT DO UPDATE SET` 里所有
    // 表达式看到的都是更新前的行，所以那边怎么排都对，这边只有这一种排法对。
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO llm_settings
             (workspace_id, ocr_provider, ocr_base_url, ocr_api_key, ocr_backend, ocr_model, updated_at)
         VALUES (?, COALESCE(?, 'mineru'), ?, ?, ?, ?, now(6))
         ON DUPLICATE KEY UPDATE
             ocr_api_key  = CASE WHEN COALESCE(?, llm_settings.ocr_provider) <> llm_settings.ocr_provider
                                 THEN VALUES(ocr_api_key)
                                 ELSE COALESCE(VALUES(ocr_api_key), llm_settings.ocr_api_key) END,
             ocr_provider = COALESCE(?, llm_settings.ocr_provider),
             ocr_base_url = VALUES(ocr_base_url),
             ocr_backend  = VALUES(ocr_backend),
             ocr_model    = CASE WHEN ? IS NULL THEN COALESCE(?, llm_settings.ocr_model)
                                 ELSE VALUES(ocr_model) END,
             updated_at   = now(6)",
    )
    .bind(workspace_id)
    .bind(provider)
    .bind(base_url)
    .bind(api_key)
    .bind(backend)
    .bind(model)
    .bind(provider)
    .bind(provider)
    .bind(provider)
    .bind(model)
    .execute(&mut *tx)
    .await?;
    let row: LlmSettings = sqlx::query_as("SELECT * FROM llm_settings WHERE workspace_id = ?")
        .bind(workspace_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    opened(row)
}

/// 转写模型的设置，跟版面识别服务一样单独存（管理页上各是一张卡片）
pub async fn upsert_transcribe(
    pool: &MySqlPool,
    workspace_id: Uuid,
    base_url: Option<&str>,
    api_key: Option<&str>,
    model: Option<&str>,
) -> AppResult<LlmSettings> {
    let api_key = secrets::seal_opt(api_key);
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO llm_settings
             (workspace_id, transcribe_base_url, transcribe_api_key, transcribe_model, updated_at)
         VALUES (?, ?, ?, ?, now(6))
         ON DUPLICATE KEY UPDATE
             transcribe_base_url = VALUES(transcribe_base_url),
             transcribe_api_key  = COALESCE(VALUES(transcribe_api_key), llm_settings.transcribe_api_key),
             transcribe_model    = VALUES(transcribe_model),
             updated_at          = now(6)",
    )
    .bind(workspace_id)
    .bind(base_url)
    .bind(api_key)
    .bind(model)
    .execute(&mut *tx)
    .await?;
    let row: LlmSettings = sqlx::query_as("SELECT * FROM llm_settings WHERE workspace_id = ?")
        .bind(workspace_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    opened(row)
}