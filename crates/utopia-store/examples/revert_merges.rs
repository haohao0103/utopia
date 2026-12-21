//! 测量台专用：不经 HTTP 审计，按创建顺序撤回一个 KB 的全部未回滚合并。
//!
//! 用法：UTOPIA_DATABASE_URL=mysql://… cargo run -p utopia-store --example revert_merges -- --kb <uuid>
//! 普通回滚应走 `resolution::revert_merge`，不要在脚本里复制其事务逻辑。

use uuid::Uuid;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut kb = None;
    while let Some(arg) = args.next() {
        if arg == "--kb" {
            kb = Some(args.next().ok_or_else(|| anyhow::anyhow!("--kb 需要 UUID"))?);
        } else {
            anyhow::bail!("未知参数：{arg}");
        }
    }
    let kb = kb.ok_or_else(|| anyhow::anyhow!("需要 --kb <uuid>"))?;
    let kb_id = Uuid::parse_str(&kb)?;
    let url = std::env::var("UTOPIA_DATABASE_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("UTOPIA_DATABASE_URL 未设置"))?;
    let pool = utopia_store::db::connect_mysql(&url, Some(2)).await?;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT BIN_TO_UUID(id) FROM entity_merges
          WHERE kb_id = UUID_TO_BIN(?) AND reverted_at IS NULL
          ORDER BY created_at DESC, id DESC",
    )
    .bind(kb_id.to_string())
    .fetch_all(&pool)
    .await?;
    let count = ids.len();
    for id in ids {
        let merge_id = Uuid::parse_str(&id)?;
        utopia_store::resolution::revert_merge(&pool, kb_id, merge_id).await?;
    }
    pool.close().await;
    println!("已撤回 {count} 次合并");
    Ok(())
}