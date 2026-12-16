//! 阶段 1 收口：`sqlx::migrate!` 在 OceanBase（MySQL 模式）上能从空库跑到最新 schema。
//!
//! 迁移脚本已全部转译成 OB 写法（`migrations/`），这里验证的是 sqlx 自己那条路——
//! 校验和、`_sqlx_migrations` 版本表、逐文件事务——而不只是"逐条语句能执行"。
//!
//! 需要真实实例，且会把 `UTOPIA_MYSQL_URL` 指向的库建满，所以默认 ignore：
//!
//! ```text
//! UTOPIA_MYSQL_URL=mysql://user:pw@host:3306/db \
//!   cargo test -p utopia-store --test ob_migrate -- --ignored --nocapture
//! ```

use utopia_store::db::{connect_mysql, migrate_mysql};

#[tokio::test]
#[ignore = "需要真实 OceanBase 实例（UTOPIA_MYSQL_URL），会建满目标库"]
async fn sqlx_migrate_runs_on_oceanbase() {
    let url = std::env::var("UTOPIA_MYSQL_URL").expect("需要环境变量 UTOPIA_MYSQL_URL");
    let pool = connect_mysql(&url, Some(4))
        .await
        .expect("连不上 OceanBase");
    migrate_mysql(&pool).await.expect("迁移失败");

    let (applied,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("读 _sqlx_migrations 失败");
    let (tables,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE()",
    )
    .fetch_one(&pool)
    .await
    .expect("读 information_schema 失败");
    println!("已应用迁移 {applied} 条，库内 {tables} 张表");
    assert!(applied > 0, "一条迁移都没应用");
}