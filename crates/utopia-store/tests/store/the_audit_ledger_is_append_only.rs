//! 审计台账在库里只增不改（0007 的 OB 形态，0137 落地）。
//!
//! 应用层本来就只写 INSERT，所以这道防线挡的是绕过应用的那条路：运维直连库、脚本、
//! 一次手滑的 UPDATE、或者有人回头想抹掉自己的痕迹。它挡不住先 DROP TRIGGER 再改的人——
//! 那道门槛换来的是「必须先动 DDL，而 DDL 会留在数据库日志里」。
//!
//! 打真库：行级 BEFORE 触发器加 SIGNAL 是 OB 上实测可用的写法（拦截时返回 1644），
//! 语法换任何别的方言都编不过，只有把一行真的写进去再试着改它才知道它挡得住。
//!
//! TRUNCATE 不在这条防线里，0137 的注释写了为什么：OB 不支持 BEFORE TRUNCATE 触发器，
//! 而当前部署的应用身份没有 GRANT OPTION，改不动表级权限。

use sqlx::MySqlPool;
use uuid::Uuid;

async fn write_one(pool: &MySqlPool, kb_id: Uuid) -> anyhow::Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO audit_events (id, kb_id, action, target_kind, detail) \
         VALUES (?, ?, 'ledger.probe', 'probe', '{}')",
    )
    .bind(id)
    .bind(kb_id)
    .execute(pool)
    .await?;
    Ok(id)
}

#[tokio::test]
async fn the_ledger_refuses_to_be_rewritten() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    // 台账的 kb_id 是裸 UUID（0007：台账不依赖它记录的对象存活），所以不必先建库
    let kb_id = Uuid::now_v7();
    let id = write_one(&pool, kb_id).await?;

    let err = sqlx::query("UPDATE audit_events SET action = 'ledger.erased' WHERE id = ?")
        .bind(id)
        .execute(&pool)
        .await
        .expect_err("UPDATE 必须被触发器拦住");
    assert!(
        err.to_string().contains("append-only"),
        "拦下的原因要说得出来：{err}"
    );

    let err = sqlx::query("DELETE FROM audit_events WHERE id = ?")
        .bind(id)
        .execute(&pool)
        .await
        .expect_err("DELETE 必须被触发器拦住");
    assert!(
        err.to_string().contains("append-only"),
        "拦下的原因要说得出来：{err}"
    );

    // 写入照常：这道防线只挡改与删，不挡记
    write_one(&pool, kb_id).await?;

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE kb_id = ?")
        .bind(kb_id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(rows, 2, "两条都在：改没改成，删没删掉");
    Ok(())
}