//! 判定落下之后建的实体也拿到它类别词绑上的类（`apply_bound`）。
//!
//! 判定那一刻的投影（`apply`）只看得见那一刻的实体；抽到一半的文档后半建的公司落成没有类的，
//! 它的属性陈述就进不了任何声明了定义域的属性的候选。没有 `UTOPIA_DATABASE_URL` 时跳过。

use super::apply_bound;
use sqlx::MySqlPool;
use uuid::Uuid;

struct Fx {
    org: Uuid,
    kb: Uuid,
    class: Uuid,
    late: Uuid,
    human: Uuid,
    other: Uuid,
}

async fn seed(pool: &MySqlPool) -> anyhow::Result<Fx> {
    let (org, ws, kb, class, late, human, other) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations(id,name) VALUES(?,'catch-up')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces(id,org_id,name) VALUES(?,?,'catch-up')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO knowledge_bases(id,workspace_id,name) VALUES(?,?,'catch-up')")
        .bind(kb)
        .bind(ws)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO entity_types(id,kb_id,`key`,label) VALUES(?,?,'company','企业')")
        .bind(class)
        .bind(kb)
        .execute(pool)
        .await?;
    // 「公司」已经绑到企业类；判定时还没有下面这些实体
    sqlx::query(
        "INSERT INTO type_bindings(id,kb_id,kind_word,type_id,status, words) VALUES(?,?,'公司',?,'bound', CAST('[]' AS JSON))",
    )
    .bind(Uuid::now_v7())
    .bind(kb)
    .bind(class)
    .execute(pool)
    .await?;
    // 判定之后抽出来的公司：类别词写法带空白，归一后是同一个词
    sqlx::query(
        "INSERT INTO entities(id,kb_id,canonical_name,specific_type, attrs) VALUES(?,?,'蓝海物流有限公司',' 公司 ', CAST('{}' AS JSON))",
    )
    .bind(late)
    .bind(kb)
    .execute(pool)
    .await?;
    // 人说了它没有类：绑定不盖人的决定
    sqlx::query(
        "INSERT INTO entities(id,kb_id,canonical_name,specific_type,type_source, attrs) VALUES(?,?,'某公司','公司','human', CAST('{}' AS JSON))",
    )
    .bind(human)
    .bind(kb)
    .execute(pool)
    .await?;
    // 别的类别词：没有绑定，不动
    sqlx::query(
        "INSERT INTO entities(id,kb_id,canonical_name,specific_type,proposed_type, attrs) VALUES(?,?,'王海','董事长','chairman', CAST('{}' AS JSON))",
    )
    .bind(other)
    .bind(kb)
    .execute(pool)
    .await?;
    Ok(Fx {
        org,
        kb,
        class,
        late,
        human,
        other,
    })
}

async fn class_of(
    pool: &MySqlPool,
    id: Uuid,
) -> anyhow::Result<(Option<Uuid>, String, Option<String>)> {
    Ok(
        sqlx::query_as("SELECT type_id, type_source, proposed_type FROM entities WHERE id=?")
            .bind(id)
            .fetch_one(pool)
            .await?,
    )
}

#[tokio::test]
async fn an_entity_built_after_the_decision_still_gets_its_class() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = crate::test_db::pool(&url).await?;
    crate::db::migrate_mysql(&pool).await?;
    let f = seed(&pool).await?;
    let run = async {
        assert_eq!(apply_bound(&pool, f.kb).await?, 1);
        assert_eq!(
            class_of(&pool, f.late).await?,
            (Some(f.class), "aligned".into(), None)
        );
        assert_eq!(
            class_of(&pool, f.human).await?,
            (None, "human".into(), None)
        );
        assert_eq!(
            class_of(&pool, f.other).await?,
            (None, "extracted".into(), Some("chairman".into()))
        );
        // 幂等：已经在那个类上的不再算改动
        assert_eq!(apply_bound(&pool, f.kb).await?, 0);
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id=?")
        .bind(f.org)
        .execute(&pool)
        .await?;
    run
}
