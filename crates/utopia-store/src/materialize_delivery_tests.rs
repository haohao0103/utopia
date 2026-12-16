//! Opt-in: requires a dedicated, otherwise idle migrated database.
//! UTOPIA_TEST_REQUIRE_DB=1 cargo test -p utopia-store --lib materialize::delivery_tests::busy_defers_without_retaining_connections -- --ignored --test-threads=1 --nocapture
use super::{materialize_in_tx, Outcome};
use crate::{jobs, materialize, phrase_bindings};
use serde_json::json;
use sqlx::{mysql::MySqlPoolOptions, MySqlPool};
use std::time::{Duration, Instant};
use utopia_core::AppResult;
use uuid::Uuid;

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
// Test-only adapter: use the real body after acquiring the production lock.
async fn try_materialize(pool: &MySqlPool, kb_id: Uuid) -> AppResult<Option<Outcome>> {
    let mut tx = pool.begin().await?;
    let acquired =
        crate::locks::try_xact_lock(&mut tx, "typed_materialize", &kb_id.to_string()).await?;
    if !acquired {
        tx.rollback().await?;
        return Ok(None);
    }
    let (outcome, _written) = materialize_in_tx(&mut tx, kb_id).await?;
    tx.commit().await?;
    Ok(Some(outcome))
}

async fn accept(
    pool: &MySqlPool,
    kb: Uuid,
    sig: &phrase_bindings::PhraseSignature,
    property: Option<Uuid>,
    budget: i32,
) -> anyhow::Result<i64> {
    let mut tx = pool.begin().await?;
    anyhow::ensure!(
        phrase_bindings::decide_on(
            &mut tx,
            kb,
            sig,
            phrase_bindings::Decision {
                relation_type_id: property,
                direction: property.map(|_| "forward"),
                status: if property.is_some() { "bound" } else { "none" },
                votes: &json!({}),
                decided_by: "person",
                basis: None,
                marks: None,
                marks_asked: false,
            }
        )
        .await?
    );
    let id = jobs::enqueue_with_max_attempts_tx(
        &mut tx,
        "test_human_phrase_materialize",
        json!({"kb_id":kb}),
        budget,
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}
async fn claim(pool: &MySqlPool, id: i64) -> anyhow::Result<jobs::Job> {
    // Restrict the production claim SQL to this test's job, never steal work.
    // OB has no UPDATE ... RETURNING: claim, then read the row back.
    let res = sqlx::query(
        "UPDATE jobs SET status='running', attempts=attempts+1, locked_at=NOW(6) WHERE id=? AND status='queued'",
    )
    .bind(id)
    .execute(pool)
    .await?;
    anyhow::ensure!(res.rows_affected() == 1, "job {id} was not queued");
    Ok(sqlx::query_as(
        "SELECT id,kind,payload,attempts,max_attempts,locked_at FROM jobs WHERE id=?",
    )
    .bind(id)
    .fetch_one(pool)
    .await?)
}
async fn handle(pool: &MySqlPool, kb: Uuid, job: &jobs::Job) -> anyhow::Result<()> {
    if try_materialize(pool, kb).await?.is_some() {
        sqlx::query("UPDATE jobs SET status='done',last_error=NULL WHERE id=?")
            .bind(job.id)
            .execute(pool)
            .await?;
    } else {
        let e = anyhow::anyhow!("typed projection busy")
            .context(utopia_core::Deferred::new(Duration::from_secs(1)));
        jobs::mark_failed(pool, job, &e).await?;
    }
    Ok(())
}
async fn status(pool: &MySqlPool, id: i64) -> anyhow::Result<String> {
    Ok(sqlx::query_scalar("SELECT status FROM jobs WHERE id=?")
        .bind(id)
        .fetch_one(pool)
        .await?)
}

#[tokio::test]
#[ignore = "requires a dedicated idle database; observes a blocked production call"]
async fn busy_defers_without_retaining_connections() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let control = crate::test_db::pool(&url).await?;
    crate::db::migrate_mysql(&control).await?;
    let pool = crate::test_db::options()
        .max_connections(2)
        .connect(&url)
        .await?;
    let (org, ws, kb, subject, object, property, statement) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations(id,name) VALUES(?,'materialize-race')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces(id,org_id,name) VALUES(?,?,'materialize-race')")
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases(id,workspace_id,name) VALUES(?,?,'materialize-race')",
    )
    .bind(kb)
    .bind(ws)
    .execute(&pool)
    .await?;
    for (id, name) in [(subject, "Acme"), (object, "London")] {
        sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES(?,?,?)")
            .bind(id)
            .bind(kb)
            .bind(name)
            .execute(&pool)
            .await?;
    }
    sqlx::query("INSERT INTO relation_types(id,kb_id,`key`,label,temporal) VALUES(?,?,'based_in','based in','state')").bind(property).bind(kb).execute(&pool).await?;
    sqlx::query("INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase) VALUES(?,?,?,?,'open','based in')").bind(statement).bind(kb).bind(subject).bind(object).execute(&pool).await?;
    let signature = phrase_bindings::signatures(&pool, kb).await?.remove(0);
    let run=async {
        let mut blocker=control.begin().await?;
        crate::locks::xact_lock(&mut blocker, "typed_materialize", &kb.to_string()).await?;
        let start=Instant::now();
        let id=tokio::time::timeout(Duration::from_secs(2),accept(&pool,kb,&signature,Some(property),3)).await??;
        let job=claim(&pool,id).await?;
        tokio::time::timeout(Duration::from_secs(2),handle(&pool,kb,&job)).await??;
        anyhow::ensure!(status(&pool,id).await?=="queued");
        for _ in 0..10 { anyhow::ensure!(tokio::time::timeout(Duration::from_secs(1),try_materialize(&pool,kb)).await??.is_none()); }
        anyhow::ensure!(tokio::time::timeout(Duration::from_secs(1),pool.acquire()).await?.is_ok());
        println!("B-T04/T07/T21 PASS busy deferred same job; two-connection pool available; elapsed_ms={}",start.elapsed().as_millis());
        // OB has no pg_stat_activity/pg_blocking_pids: watch GV$OB_LOCKS instead —
        // a TR request row with ID2 = blocker's session means someone waits on its row lock.
        let blocker_sid: i64 = sqlx::query_scalar("SELECT CAST(CONNECTION_ID() AS SIGNED)").fetch_one(&mut *blocker).await?;
        let production_pool = pool.clone();
        let production = tokio::spawn(async move { super::materialize(&production_pool, kb).await });
        let mut production = AbortOnDrop(production);
        let observed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM oceanbase.`GV$OB_LOCKS` WHERE TYPE='TR' AND REQUEST<>'NONE' AND ID2=?")
                    .bind(blocker_sid).fetch_one(&control).await?;
                if waiting > 0 { break anyhow::Ok(()); }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await;
        if !matches!(observed, Ok(Ok(()))) {
            blocker.rollback().await?;
            production.0.abort(); let _ = (&mut production.0).await;
            anyhow::bail!("production materialize did not wait on the test lock: {observed:?}");
        }
        println!("production materialize observed blocked via GV$OB_LOCKS");
        blocker.rollback().await?;
        tokio::time::timeout(Duration::from_secs(5), &mut production.0).await???;

        handle(&pool,kb,&claim(&pool,id).await?).await?;
        anyhow::ensure!(materialize::count(&pool,kb).await?==1);

        anyhow::Ok(())
    }.await;
    sqlx::query("DELETE FROM jobs WHERE (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.kb_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs)=?")
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id=?")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    control.close().await;
    run
}