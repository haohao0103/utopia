//! A merge keeps distinct open phrases and the sources of deduplicated typed facts.

use sqlx::MySqlPool;
use utopia_store::resolution;
use uuid::Uuid;

#[tokio::test]
async fn merging_preserves_open_phrases_and_the_surviving_typed_rows_sources() -> anyhow::Result<()>
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let [org, ws, kb, class, target, source, place, property, binding, withdrawn, ships, receives, based, kept, dropped] =
        std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        // Locally generated UUIDs only. The keeper has a corrected end, but its
        // original source was withdrawn; the duplicate has the only live source.
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES (UUID_TO_BIN('{org}'),'merge-statements');
             INSERT INTO workspaces(id,org_id,name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'),'merge-statements');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'),'merge-statements');
             INSERT INTO entity_types(id,kb_id,`key`,label) VALUES (UUID_TO_BIN('{class}'),UUID_TO_BIN('{kb}'),'thing','Thing');
             INSERT INTO entities(id,kb_id,type_id,canonical_name, attrs) VALUES
                  (UUID_TO_BIN('{target}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Harbor Bakery', CAST('{{}}' AS JSON)),
                  (UUID_TO_BIN('{source}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Harbor', CAST('{{}}' AS JSON)),
                  (UUID_TO_BIN('{place}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Port Ellen', CAST('{{}}' AS JSON));
             INSERT INTO relation_types (id,kb_id,`key`,label,temporal)
                  VALUES (UUID_TO_BIN('{property}'),UUID_TO_BIN('{kb}'),'headquartered_in','headquartered in','state');
             INSERT INTO phrase_bindings
                  (id,kb_id,phrase,subject_type_id,object_type_id,object_is_value,
                   relation_type_id,direction,status, examples)
                  VALUES (UUID_TO_BIN('{binding}'),UUID_TO_BIN('{kb}'),'is based in',UUID_TO_BIN('{class}'),UUID_TO_BIN('{class}'),false,UUID_TO_BIN('{property}'),'forward','bound', CAST('[]' AS JSON));
             INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  (UUID_TO_BIN('{withdrawn}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{target}'),UUID_TO_BIN('{place}'),'open','is based in',0.9),
                  (UUID_TO_BIN('{ships}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{target}'),UUID_TO_BIN('{place}'),'open','ships to',0.9),
                  (UUID_TO_BIN('{receives}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{target}'),UUID_TO_BIN('{place}'),'open','receives from',0.9),
                  (UUID_TO_BIN('{based}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{source}'),UUID_TO_BIN('{place}'),'open','is based in',0.9);
             UPDATE facts SET invalidated_at = now(6) WHERE id = UUID_TO_BIN('{withdrawn}');
             INSERT INTO facts
                  (id,kb_id,subject_id,predicate_id,object_id,confidence,from_statement_id,
                   recorded_at,valid_to,valid_to_precision,corrected_ends) VALUES
                  (UUID_TO_BIN('{kept}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{target}'),UUID_TO_BIN('{property}'),UUID_TO_BIN('{place}'),0.9,UUID_TO_BIN('{withdrawn}'),
                   '2024-01-01','2025-01-01','year','end'),
                  (UUID_TO_BIN('{dropped}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{source}'),UUID_TO_BIN('{property}'),UUID_TO_BIN('{place}'),0.9,UUID_TO_BIN('{based}'),
                   '2024-02-01',NULL,NULL,NULL);
             INSERT INTO typed_fact_sources (fact_id,statement_id) VALUES
                  (UUID_TO_BIN('{kept}'),UUID_TO_BIN('{withdrawn}')), (UUID_TO_BIN('{dropped}'),UUID_TO_BIN('{based}'));"
        ))
        .execute(&pool)
        .await?;

        let merge = resolution::merge_entities(&pool, kb, source, target, None, "test").await?;
        let live: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM facts WHERE kb_id = ? AND subject_id = ?
               AND layer = 'open' AND invalidated_at IS NULL ORDER BY id",
        )
        .bind(kb)
        .bind(target)
        .fetch_all(&pool)
        .await?;
        let mut expected = vec![ships, receives, based];
        expected.sort();
        assert_eq!(live, expected, "different phrases, including those already on the target, survive");
        let invalidated: sqlx::types::Json<Vec<Uuid>> = sqlx::query_scalar(
            "SELECT invalidated_facts FROM entity_merges WHERE id = ?",
        )
        .bind(merge)
        .fetch_one(&pool)
        .await?;
        assert_eq!(invalidated.0, vec![dropped]);
        let has_source: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM typed_fact_sources WHERE fact_id = ? AND statement_id = ?)",
        )
        .bind(kept)
        .bind(based)
        .fetch_one(&pool)
        .await?;
        assert!(has_source, "the surviving typed row inherits the duplicate's live source");

        assert_eq!(
            utopia_store::materialize::materialize(&pool, kb).await?,
            utopia_store::materialize::Outcome::default(),
            "materialization must neither retire the keeper nor rederive its uncorrected interval"
        );
        let unchanged: bool = sqlx::query_scalar(
            "SELECT invalidated_at IS NULL AND valid_to = CAST('2025-01-01' AS DATETIME)
                    AND valid_to_precision = 'year' AND corrected_ends = 'end'
               FROM facts WHERE id = ?",
        )
        .bind(kept)
        .fetch_one(&pool)
        .await?;
        assert!(unchanged);
        anyhow::Ok(())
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