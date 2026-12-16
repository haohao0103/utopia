//! An old version keeps no vector: a chunk superseded longer ago than the window loses
//! its vector and keeps its row, cited or not. A chunk superseded more recently and a
//! live one keep both. So does every chunk of a deleted document, which a restore makes
//! live again.

use chrono::{Duration, Utc};
use sqlx::MySqlPool;
use utopia_store::retention::prune_superseded;
use uuid::Uuid;

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Row {
    id: Uuid,
    has_vector: bool,
}

async fn rows(pool: &MySqlPool, kb: Uuid) -> anyhow::Result<Vec<Row>> {
    Ok(sqlx::query_as(
        "SELECT id, embedding IS NOT NULL AS has_vector FROM chunks WHERE kb_id = ? ORDER BY seq",
    )
    .bind(kb)
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
async fn a_chunk_superseded_ten_days_ago_keeps_its_row_and_loses_its_vector_in_a_seven_day_window(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let [org, ws, kb, class, ada, bea, fact, doc, live, recent, old, cited] =
        std::array::from_fn(|_| Uuid::now_v7());
    let now = Utc::now();
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES (UUID_TO_BIN('{org}'),'prune');
             INSERT INTO workspaces(id,org_id,name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'),'prune');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'),'prune');
             INSERT INTO entity_types(id,kb_id,`key`,label) VALUES (UUID_TO_BIN('{class}'),UUID_TO_BIN('{kb}'),'thing','Thing');
             INSERT INTO entities(id,kb_id,type_id,canonical_name) VALUES
                  (UUID_TO_BIN('{ada}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Ada'), (UUID_TO_BIN('{bea}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Bea');
             INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence)
                  VALUES (UUID_TO_BIN('{fact}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ada}'),UUID_TO_BIN('{bea}'),'open','knows',0.9);
             INSERT INTO documents(id,kb_id,filename,sha256) VALUES (UUID_TO_BIN('{doc}'),UUID_TO_BIN('{kb}'),'a.md','sha-{doc}');"
        ))
        .execute(&pool)
        .await?;
        for (id, seq, superseded_at) in [
            (live, 0, None),
            (recent, 1, Some(now - Duration::hours(2))),
            (old, 2, Some(now - Duration::days(10))),
            (cited, 3, Some(now - Duration::days(10))),
        ] {
            sqlx::query(
                "INSERT INTO chunks (id, kb_id, document_id, seq, text, embedding, superseded_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(kb)
            .bind(doc)
            .bind(seq)
            .bind(format!("chunk {seq}"))
            .bind(utopia_store::test_db::padded_vector(&[0.1, 0.2, 0.3]))
            .bind(superseded_at)
            .execute(&pool)
            .await?;
        }
        sqlx::query("INSERT INTO fact_evidence (fact_id, chunk_id, document_id, quote) VALUES (?, ?, ?, 'q')")
            .bind(fact)
            .bind(cited)
            .bind(doc)
            .execute(&pool)
            .await?;

        assert_eq!(prune_superseded(&pool, kb, 7).await?, 2);
        assert_eq!(
            rows(&pool, kb).await?,
            vec![
                Row {
                    id: live,
                    has_vector: true
                },
                Row {
                    id: recent,
                    has_vector: true
                },
                Row {
                    id: old,
                    has_vector: false
                },
                Row {
                    id: cited,
                    has_vector: false
                },
            ]
        );
        let evidence: (i64,) =
            sqlx::query_as("SELECT count(*) FROM fact_evidence WHERE fact_id = ?")
                .bind(fact)
                .fetch_one(&pool)
                .await?;
        assert_eq!(evidence.0, 1, "the evidence survives with its chunk");

        assert_eq!(
            prune_superseded(&pool, kb, 7).await?,
            0,
            "a second pass finds nothing"
        );
        assert_eq!(
            prune_superseded(&pool, kb, 0).await?,
            0,
            "a window of 0 days is 1 day, so the chunk superseded 2 hours ago keeps its vector"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;

    sqlx::query("DELETE FROM knowledge_bases WHERE id = ?")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

#[tokio::test]
async fn a_document_restored_after_ten_days_in_the_trash_still_has_its_vector() -> anyhow::Result<()>
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let [org, ws, kb, doc, chunk] = std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES (UUID_TO_BIN('{org}'),'prune-trash');
             INSERT INTO workspaces(id,org_id,name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'),'prune-trash');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'),'prune-trash');
             INSERT INTO documents(id,kb_id,filename,sha256) VALUES (UUID_TO_BIN('{doc}'),UUID_TO_BIN('{kb}'),'a.md','sha-{doc}');"
        ))
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO chunks (id, kb_id, document_id, seq, text, embedding)
             VALUES (?, ?, ?, 0, 'chunk 0', ?)",
        )
        .bind(chunk)
        .bind(kb)
        .bind(doc)
        .bind(utopia_store::test_db::padded_vector(&[0.1, 0.2, 0.3]))
        .execute(&pool)
        .await?;
        utopia_store::documents::delete(&pool, kb, doc, None).await?;
        sqlx::query("UPDATE chunks SET superseded_at = ? WHERE id = ?")
            .bind(Utc::now() - Duration::days(10)).bind(chunk)
            .execute(&pool)
            .await?;

        assert_eq!(
            prune_superseded(&pool, kb, 7).await?,
            0,
            "a deleted document's chunks are left whole"
        );
        utopia_store::documents::restore(&pool, kb, doc).await?;
        assert_eq!(
            rows(&pool, kb).await?,
            vec![Row {
                id: chunk,
                has_vector: true
            }]
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;

    sqlx::query("DELETE FROM knowledge_bases WHERE id = ?")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}