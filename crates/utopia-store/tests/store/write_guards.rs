//! 造「存量坏行」时摘掉、造完装回的写入侧出处守卫，以及串行这把全局开关的锁。
//!
//! OB 没有 PG 的 `session_replication_role`，`SET FOREIGN_KEY_CHECKS = 0` 只管外键、
//! 管不住 0138 的 `kbguard_*` 触发器——不摘掉，越库写入当场就被拒。迁移记录里
//! 0138/0140/0141/0142/0144 已经打过勾，`migrate_mysql` 不会再跑它们，装回只能自己
//! 整份重放（幂等：按触发器名查过才建）。

use sqlx::MySqlPool;

/// 摘守卫的测试串行跑：守卫是整库共享的，摘掉的那段时间里同进程的其他测试
/// 不能既写库又指望写入侧的断言成立。
pub static DB_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 摘掉 0138 的全部出处守卫（`kbguard_` 前缀），给造存量坏行腾路。
pub async fn drop_write_guards(pool: &MySqlPool) -> anyhow::Result<()> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS
          WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME LIKE 'kbguard\\_%'",
    )
    .fetch_all(pool)
    .await?;
    for name in names {
        sqlx::query(&format!("DROP TRIGGER IF EXISTS `{name}`"))
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// 把守卫装回去：整份重放 0138 + 0140 + 0141 + 0142 + 0144（幂等，按触发器名查过才建）。
///
/// 0140/0141/0142/0144 不能省：[`drop_write_guards`] 摘的是全部 `kbguard_*`，其中就包括
/// facts / relation_types 那四条读影子索引的同表自指守卫、errata_actions 那条
/// new_fact 守卫，以及 name_vectors / ontology_regression_cases 那两条不可过户；只装回
/// 0138 的话，共享库上这些边会一直没人看管，后面跑的测试跟着假绿或假红。
pub async fn restore_write_guards(pool: &MySqlPool) -> anyhow::Result<()> {
    for sql in [
        include_str!("../../../../migrations/0138_the_provenance_guards_are_enforced_on_ob.sql"),
        include_str!(
            "../../../../migrations/0140_the_self_reference_guards_read_a_shadow_index.sql"
        ),
        include_str!(
            "../../../../migrations/0141_the_relation_self_links_read_a_shadow_index.sql"
        ),
        include_str!("../../../../migrations/0142_errata_new_fact_stays_in_its_kb.sql"),
        include_str!("../../../../migrations/0144_the_remaining_guards_are_enforced_on_ob.sql"),
    ] {
        sqlx::raw_sql(sql).execute(pool).await?;
    }
    Ok(())
}