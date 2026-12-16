use sqlx::MySqlPool;
use utopia_core::models::{Role, Workspace};
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

pub async fn list_for_user(pool: &MySqlPool, user_id: Uuid) -> AppResult<Vec<Workspace>> {
    let rows = sqlx::query_as(
        "SELECT w.* FROM workspaces w
         JOIN memberships m ON m.workspace_id = w.id
         WHERE m.user_id = ?
         ORDER BY w.created_at",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// 在用户所属组织内新建工作区，创建者为 owner。
pub async fn create(
    pool: &MySqlPool,
    org_id: Uuid,
    user_id: Uuid,
    name: &str,
) -> AppResult<Workspace> {
    let mut tx = pool.begin().await?;
    let ws_id = Uuid::now_v7();
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, ?)")
        .bind(ws_id)
        .bind(org_id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    let ws: Workspace = sqlx::query_as("SELECT * FROM workspaces WHERE id = ?")
        .bind(ws_id)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships (user_id, workspace_id, role) VALUES (?, ?, ?)")
        .bind(user_id)
        .bind(ws.id)
        .bind(Role::Owner.as_str())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(ws)
}

pub async fn get(pool: &MySqlPool, id: Uuid) -> AppResult<Workspace> {
    sqlx::query_as("SELECT * FROM workspaces WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)
}

/// 取用户在工作区中的角色；非成员返回 None。
pub async fn role_of(pool: &MySqlPool, user_id: Uuid, workspace_id: Uuid) -> AppResult<Option<Role>> {
    let role: Option<(String,)> =
        sqlx::query_as("SELECT role FROM memberships WHERE user_id = ? AND workspace_id = ?")
            .bind(user_id)
            .bind(workspace_id)
            .fetch_optional(pool)
            .await?;
    Ok(role.and_then(|(r,)| Role::parse(&r)))
}

/// 权限检查：非成员 → NotFound（不泄露存在性）；角色不足 → Forbidden。
pub async fn require_role(
    pool: &MySqlPool,
    user_id: Uuid,
    workspace_id: Uuid,
    min: Role,
) -> AppResult<Role> {
    match role_of(pool, user_id, workspace_id).await? {
        None => Err(AppError::NotFound),
        Some(r) if r >= min => Ok(r),
        Some(_) => Err(AppError::Forbidden),
    }
}

pub async fn rename(pool: &MySqlPool, id: Uuid, name: &str) -> AppResult<Workspace> {
    // OB 没有 RETURNING：UPDATE 与回查在同一个事务里
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE workspaces SET name = ? WHERE id = ?")
        .bind(name)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let ws = sqlx::query_as("SELECT * FROM workspaces WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    tx.commit().await?;
    Ok(ws)
}

pub async fn delete(pool: &MySqlPool, id: Uuid) -> AppResult<()> {
    let res = sqlx::query("DELETE FROM workspaces WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}