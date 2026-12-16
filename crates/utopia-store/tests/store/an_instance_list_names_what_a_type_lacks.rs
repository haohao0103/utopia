//! 一个类的实例列表能只列缺某条关系的成员（#1269）。
//!
//! 「哪些人没写雇主」：连着的方式不止类型化的一行——开放陈述照文档的字写（大小写、
//! 空白不同也是同一个短语）、逆关系从另一头写（`Acme employs Cy`）、绑到这个属性的
//! 短语（`is employed by`）、规则推出来的一行也算。五种连上的成员都不列，只剩真的什么
//! 都没有的那个。
//!
//! 没有 `UTOPIA_DATABASE_URL` 时跳过而不是失败。自建自拆，绝不碰已有的库。

use sqlx::MySqlPool;
use utopia_store::ontology::{entity_instances, link_predicate, Lacking, LinkEnd};
use uuid::Uuid;

const ORG: &str = "instances-lacking-test";

async fn names_lacking(
    pool: &MySqlPool,
    kb: Uuid,
    person: Uuid,
    predicate: &str,
    end: LinkEnd,
) -> anyhow::Result<(Vec<String>, i64)> {
    let predicate = link_predicate(pool, kb, predicate).await?;
    let lacking = Lacking {
        predicate: &predicate,
        end,
    };
    let (rows, total) = entity_instances(pool, kb, person, Some(lacking), 50, 0).await?;
    Ok((rows.into_iter().map(|r| r.name).collect(), total))
}

#[tokio::test]
async fn a_member_linked_any_way_is_not_listed_as_lacking() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    sqlx::query("DELETE FROM organizations WHERE name = ?")
        .bind(ORG)
        .execute(&pool)
        .await?;
    let id = Uuid::now_v7;
    let (org, ws, kb, person, company) = (id(), id(), id(), id(), id());
    let (works_for, employs) = (id(), id());
    let (ann, bo, cy, dee, eve, fay, acme) = (id(), id(), id(), id(), id(), id(), id());
    sqlx::raw_sql(&format!(
        r#"
        INSERT INTO organizations (id, name) VALUES (UUID_TO_BIN('{org}'), '{ORG}');
        INSERT INTO workspaces (id, org_id, name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'), '{ORG}');
        INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'), '{ORG}');
        INSERT INTO entity_types (id, kb_id, `key`, label) VALUES
            (UUID_TO_BIN('{person}'),UUID_TO_BIN('{kb}'), 'person', 'Person'),
            (UUID_TO_BIN('{company}'),UUID_TO_BIN('{kb}'), 'company', 'Company');
        INSERT INTO relation_types (id, kb_id, `key`, label) VALUES
            (UUID_TO_BIN('{works_for}'),UUID_TO_BIN('{kb}'), 'works_for', 'worksFor');
        INSERT INTO relation_types (id, kb_id, `key`, label, inverse_of) VALUES
            (UUID_TO_BIN('{employs}'),UUID_TO_BIN('{kb}'), 'employs', 'employs',UUID_TO_BIN('{works_for}'));
        INSERT INTO entities (id, kb_id, type_id, canonical_name, attrs) VALUES
            (UUID_TO_BIN('{ann}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{person}'), 'Ann', CAST('{{}}' AS JSON)), (UUID_TO_BIN('{bo}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{person}'), 'Bo', CAST('{{}}' AS JSON)),
            (UUID_TO_BIN('{cy}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{person}'), 'Cy', CAST('{{}}' AS JSON)), (UUID_TO_BIN('{dee}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{person}'), 'Dee', CAST('{{}}' AS JSON)),
            (UUID_TO_BIN('{eve}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{person}'), 'Eve', CAST('{{}}' AS JSON)), (UUID_TO_BIN('{fay}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{person}'), 'Fay', CAST('{{}}' AS JSON)),
            (UUID_TO_BIN('{acme}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{company}'), 'Acme', CAST('{{}}' AS JSON));
        -- 类型化、逆关系从另一头写
        INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id) VALUES
            (UUID_TO_BIN('{f1}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ann}'),UUID_TO_BIN('{works_for}'),UUID_TO_BIN('{acme}')),
            (UUID_TO_BIN('{f2}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{acme}'),UUID_TO_BIN('{employs}'),UUID_TO_BIN('{cy}'));
        -- 开放陈述：照写的短语、绑到属性的短语；Dee 只有一条不相干的
        INSERT INTO facts (id, kb_id, subject_id, object_id, layer, phrase) VALUES
            (UUID_TO_BIN('{f3}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{bo}'),UUID_TO_BIN('{acme}'), 'open', ' Works_For'),
            (UUID_TO_BIN('{f4}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{eve}'),UUID_TO_BIN('{acme}'), 'open', 'is  employed by'),
            (UUID_TO_BIN('{f5}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{dee}'),UUID_TO_BIN('{ann}'), 'open', 'mentors');
        INSERT INTO phrase_bindings (id, kb_id, phrase, subject_type_id, object_type_id,
                                     relation_type_id, direction, status, examples) VALUES
            (UUID_TO_BIN('{b1}'),UUID_TO_BIN('{kb}'), 'is employed by',UUID_TO_BIN('{person}'),UUID_TO_BIN('{company}'),UUID_TO_BIN('{works_for}'), 'forward', 'bound', CAST('[]' AS JSON));
        INSERT INTO rules (id, kb_id, predicate_id, kind) VALUES
            (UUID_TO_BIN('{rule}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{works_for}'), 'transitive');
        INSERT INTO derived_facts (id, kb_id, subject_id, predicate_id, object_id, rule_id) VALUES
            (UUID_TO_BIN('{d1}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{fay}'),UUID_TO_BIN('{works_for}'),UUID_TO_BIN('{acme}'),UUID_TO_BIN('{rule}'));
        "#,
        f1 = id(),
        f2 = id(),
        f3 = id(),
        f4 = id(),
        f5 = id(),
        b1 = id(),
        rule = id(),
        d1 = id(),
    ))
    .execute(&pool)
    .await?;

    let lacking_employer = names_lacking(&pool, kb, person, "works_for", LinkEnd::Out).await?;
    assert_eq!(lacking_employer, (vec!["Dee".to_owned()], 1));
    let predicate = link_predicate(&pool, kb, "works_for").await?;
    assert_eq!(predicate.relation_type_id, Some(works_for));
    assert_eq!(predicate.phrases(), ["is employed by", "works_for"]);

    // 开放短语、看宾语那端：只有 Ann 被人 mentors 过
    let never_mentored = names_lacking(&pool, kb, person, "Mentors", LinkEnd::In).await?;
    assert_eq!(
        never_mentored,
        (
            ["Bo", "Cy", "Dee", "Eve", "Fay"]
                .map(str::to_owned)
                .to_vec(),
            5
        )
    );

    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    Ok(())
}
