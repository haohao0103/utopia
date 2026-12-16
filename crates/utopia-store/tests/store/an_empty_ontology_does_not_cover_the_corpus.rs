//! 文档说了、本体还放不下的有多少：没绑到类的类别词、没绑到属性的短语形状。
//!
//! 工作台从前拿 0003 的 `ontology_misses` 说「本体覆盖了语料」，而开放图谱的抽取不往那张表
//! 里写：一个一个类都没有的库，二十二个类别词没着落，页面上写的是「覆盖了」。这两个数是
//! 本体代理读的那两样（0061 决定 2），别的库的不算。
//!
//! 没有 `UTOPIA_DATABASE_URL` 时跳过而不是失败。自建自拆，绝不碰已有的库。

use sqlx::MySqlPool;
use utopia_store::ontology::{uncovered, Uncovered};
use uuid::Uuid;

const ORG: &str = "empty-ontology-does-not-cover-test";

#[tokio::test]
async fn kind_words_and_phrases_with_no_place_are_counted_per_base() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    sqlx::query("DELETE FROM organizations WHERE name = ?")
        .bind(ORG)
        .execute(&pool)
        .await?;
    let (org, ws, kb, other, person, leads) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES (UUID_TO_BIN('{org}'),'{ORG}');
         INSERT INTO workspaces(id,org_id,name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'),'{ORG}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'),'a'), (UUID_TO_BIN('{other}'),UUID_TO_BIN('{ws}'),'b');"
    ))
    .execute(&pool)
    .await?;

    let run = async {
        // 什么都还没读过：没有要等的
        let none = Uncovered {
            kind_words: 0,
            phrases: 0,
        };
        assert_eq!(uncovered(&pool, kb).await?, none);

        // 读过文档、一个类都没有：每个类别词都没着落
        for word in ["person", "project", "city"] {
            sqlx::query(
                "INSERT INTO type_bindings (id, kb_id, kind_word, status, words) VALUES (?, ?, ?, 'none', CAST('[]' AS JSON))",
            )
            .bind(Uuid::now_v7())
            .bind(kb)
            .bind(word)
            .execute(&pool)
            .await?;
        }
        assert_eq!(uncovered(&pool, kb).await?.kind_words, 3);

        // 加了一个类、一条属性：绑上的不算，判成 none 的和两票不一致的都算
    sqlx::raw_sql(&format!(
            "INSERT INTO entity_types(id,kb_id,`key`,label) VALUES (UUID_TO_BIN('{person}'),UUID_TO_BIN('{kb}'),'person','person');
             INSERT INTO relation_types(id,kb_id,`key`,label,kind,temporal,description)
                 VALUES (UUID_TO_BIN('{leads}'),UUID_TO_BIN('{kb}'),'leads','leads','relation','state','');
             UPDATE type_bindings SET status='bound', type_id=UUID_TO_BIN('{person}')
              WHERE kb_id=UUID_TO_BIN('{kb}') AND kind_word='person';
             UPDATE type_bindings SET status='undecided' WHERE kb_id=UUID_TO_BIN('{kb}') AND kind_word='city';
             INSERT INTO phrase_bindings (id, kb_id, phrase, subject_type_id, status, relation_type_id, direction, examples)
                 VALUES (UUID_TO_BIN('{}'),UUID_TO_BIN('{kb}'),'负责',UUID_TO_BIN('{person}'),'bound',UUID_TO_BIN('{leads}'),'forward', CAST('[]' AS JSON)),
                        (UUID_TO_BIN('{}'),UUID_TO_BIN('{kb}'),'汇报给',UUID_TO_BIN('{person}'),'none',NULL,NULL, CAST('[]' AS JSON)),
                        (UUID_TO_BIN('{}'),UUID_TO_BIN('{kb}'),'调任',UUID_TO_BIN('{person}'),'undecided',NULL,NULL, CAST('[]' AS JSON));
             INSERT INTO type_bindings (id, kb_id, kind_word, status, words) VALUES (UUID_TO_BIN('{}'),UUID_TO_BIN('{other}'),'supplier','none', CAST('[]' AS JSON));",
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        ))
        .execute(&pool)
        .await?;
        assert_eq!(
            uncovered(&pool, kb).await?,
            Uncovered {
                kind_words: 2,
                phrases: 2,
            }
        );
        assert_eq!(uncovered(&pool, other).await?.kind_words, 1, "each base counts its own");
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}