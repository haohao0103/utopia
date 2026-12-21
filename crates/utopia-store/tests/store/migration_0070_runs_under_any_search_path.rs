//! DB 层守卫在 OB 上的安装完整性与拒绝语义（0137–0144）。
//!
//! PG 时代这份测试验证 0070/0091 的复合外键与触发器函数在任意 search_path 下都能装上。
//! OB 没有 search_path，也没有 `DEFERRABLE` 复合外键；同库引用改由 0138–0142 的
//! `kbguard_*` 触发器、单列外键与影子索引承担，审计台账由 0137 的触发器守住。这里按
//! `information_schema` 验收：
//!   1. 47 条 `kbguard_*`、10 条影子索引维护与联动触发器、2 条审计台账触发器全部在场，
//!      挂的表、事件、时机对得上；
//!   2. 绕过 store 层的直连写入（跨库边、kb 过户、同表自引用跨库、errata 指向别库事实）
//!      一律返回 1644，且消息说得清是哪条不变量；
//!   3. 同库的合法写入照常通过（防误伤）。
//!
//! 没有 `UTOPIA_DATABASE_URL` 时跳过。

use anyhow::Context;
use sqlx::MySqlPool;
use std::collections::HashMap;
use uuid::Uuid;

/// 被引表的「kb 归属不可过户」守卫：触发器名 → 表名
const KEEP_KB_GUARDS: &[(&str, &str)] = &[
    (
        "kbguard_attribute_rule_versions_keep_their_kb",
        "attribute_rule_versions",
    ),
    ("kbguard_attribute_rules_keep_their_kb", "attribute_rules"),
    ("kbguard_derived_facts_keep_their_kb", "derived_facts"),
    ("kbguard_documents_keep_their_kb", "documents"),
    ("kbguard_entities_keep_their_kb", "entities"),
    (
        "kbguard_entity_type_disjoint_keep_their_kb",
        "entity_type_disjoint",
    ),
    ("kbguard_entity_types_keep_their_kb", "entity_types"),
    ("kbguard_errata_actions_keep_their_kb", "errata_actions"),
    ("kbguard_errata_runs_keep_their_kb", "errata_runs"),
    ("kbguard_facts_keep_their_kb", "facts"),
    (
        "kbguard_implication_rules_keep_their_kb",
        "implication_rules",
    ),
    ("kbguard_name_vectors_keep_their_kb", "name_vectors"),
    (
        "kbguard_ontology_regression_cases_keep_their_kb",
        "ontology_regression_cases",
    ),
    ("kbguard_phrase_bindings_keep_their_kb", "phrase_bindings"),
    ("kbguard_phrase_readings_keep_their_kb", "phrase_readings"),
    ("kbguard_relation_types_keep_their_kb", "relation_types"),
    ("kbguard_rules_keep_their_kb", "rules"),
    ("kbguard_time_mentions_keep_their_kb", "time_mentions"),
    ("kbguard_type_bindings_keep_their_kb", "type_bindings"),
];

/// 跨库引用边的守卫基名 → 表名；每张表各有 INSERT / UPDATE 两条
const EDGE_GUARDS: &[(&str, &str)] = &[
    (
        "kbguard_attribute_rule_conditions_same_kb",
        "attribute_rule_conditions",
    ),
    ("kbguard_entity_type_parents_same_kb", "entity_type_parents"),
    ("kbguard_errata_actions_new_fact", "errata_actions"),
    ("kbguard_fact_derivations_same_kb", "fact_derivations"),
    ("kbguard_fact_evidence_same_kb", "fact_evidence"),
    ("kbguard_fact_qualifiers_same_kb", "fact_qualifiers"),
    ("kbguard_facts_self_same_kb", "facts"),
    ("kbguard_implied_fact_sources_same_kb", "implied_fact_sources"),
    (
        "kbguard_relation_type_domains_same_kb",
        "relation_type_domains",
    ),
    (
        "kbguard_relation_type_qualifiers_same_kb",
        "relation_type_qualifiers",
    ),
    (
        "kbguard_relation_type_ranges_same_kb",
        "relation_type_ranges",
    ),
    ("kbguard_relation_types_self_same_kb", "relation_types"),
    (
        "kbguard_statement_qualifiers_same_kb",
        "statement_qualifiers",
    ),
    ("kbguard_typed_fact_sources_same_kb", "typed_fact_sources"),
];

/// 影子索引维护、作废联动与审计台账触发器：触发器名 → (表, 事件, 时机)
const OTHER_GUARDS: &[(&str, &str, &str, &str)] = &[
    ("audit_events_no_update", "audit_events", "UPDATE", "BEFORE"),
    ("audit_events_no_delete", "audit_events", "DELETE", "BEFORE"),
    ("fact_kb_index_after_insert", "facts", "INSERT", "AFTER"),
    ("fact_kb_index_after_update", "facts", "UPDATE", "AFTER"),
    ("fact_kb_index_after_delete", "facts", "DELETE", "AFTER"),
    (
        "relation_type_kb_index_after_insert",
        "relation_types",
        "INSERT",
        "AFTER",
    ),
    (
        "relation_type_kb_index_after_update",
        "relation_types",
        "UPDATE",
        "AFTER",
    ),
    (
        "relation_type_kb_index_after_delete",
        "relation_types",
        "DELETE",
        "AFTER",
    ),
    ("fact_live_index_after_insert", "facts", "INSERT", "AFTER"),
    ("fact_live_index_after_update", "facts", "UPDATE", "AFTER"),
    ("fact_live_index_after_delete", "facts", "DELETE", "AFTER"),
    (
        "facts_invalidation_follows_through_to_conflicts",
        "facts",
        "UPDATE",
        "AFTER",
    ),
];

type TriggerMap = HashMap<String, (String, String, String)>;

async fn triggers(pool: &MySqlPool) -> anyhow::Result<TriggerMap> {
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE, EVENT_MANIPULATION, ACTION_TIMING
           FROM information_schema.TRIGGERS
          WHERE TRIGGER_SCHEMA = DATABASE()",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(name, table, event, timing)| {
            (
                name,
                (table.to_lowercase(), event.to_uppercase(), timing.to_uppercase()),
            )
        })
        .collect())
}

fn assert_trigger(
    found: &TriggerMap,
    name: &str,
    table: &str,
    event: &str,
    timing: &str,
) {
    let (actual_table, actual_event, actual_timing) = found
        .get(name)
        .unwrap_or_else(|| panic!("守卫 {name} 不在库里：迁移没装上或被人删了"));
    assert_eq!(actual_table, table, "{name} 挂错了表");
    assert_eq!(actual_event, event, "{name} 的事件不对");
    assert_eq!(actual_timing, timing, "{name} 的时机不对");
}

#[tokio::test]
async fn every_guard_trigger_is_installed() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let found = triggers(&pool).await?;

    for (name, table) in KEEP_KB_GUARDS {
        assert_trigger(&found, name, table, "UPDATE", "BEFORE");
    }
    for (base, table) in EDGE_GUARDS {
        for (suffix, event) in [("_ins", "INSERT"), ("_upd", "UPDATE")] {
            assert_trigger(&found, &format!("{base}{suffix}"), table, event, "BEFORE");
        }
    }
    for (name, table, event, timing) in OTHER_GUARDS {
        assert_trigger(&found, name, table, event, timing);
    }

    let kbguard_count = found
        .keys()
        .filter(|name| name.starts_with("kbguard_"))
        .count();
    assert_eq!(
        kbguard_count, 47,
        "kbguard_* 一共 47 条（19 条不可过户 + 14 组 INSERT/UPDATE 跨库边），多一条少一条都说明清单与库对不上"
    );

    for table in ["fact_kb_index", "relation_type_kb_index", "fact_live_index"] {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.TABLES
              WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?",
        )
        .bind(table)
        .fetch_one(&pool)
        .await?;
        assert_eq!(exists, 1, "影子索引 {table} 必须在场");
    }
    Ok(())
}

struct TwoKbs {
    org: Uuid,
    a: Uuid,
    b: Uuid,
    doc_a: Uuid,
    doc_b: Uuid,
    chunk_a: Uuid,
    chunk_b: Uuid,
    ent_a: Uuid,
    fact_a: Uuid,
    fact_b: Uuid,
    run_a: Uuid,
}

async fn seed(pool: &MySqlPool) -> anyhow::Result<TwoKbs> {
    let (org, ws, a, b) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (doc_a, doc_b) = (Uuid::now_v7(), Uuid::now_v7());
    let (chunk_a, chunk_b) = (Uuid::now_v7(), Uuid::now_v7());
    let (ent_a, ent_b) = (Uuid::now_v7(), Uuid::now_v7());
    let (fact_a, fact_b) = (Uuid::now_v7(), Uuid::now_v7());
    let run_a = Uuid::now_v7();

    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, 'guard-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, 'guard-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    for kb in [a, b] {
        sqlx::query("INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, 'guard-test')")
            .bind(kb)
            .bind(ws)
            .execute(pool)
            .await?;
    }
    for (id, kb, name) in [(doc_a, a, "a.md"), (doc_b, b, "b.md")] {
        sqlx::query(
            "INSERT INTO documents (id, kb_id, filename, sha256, status, external_key)
             VALUES (?, ?, ?, ?, 'ready', ?)",
        )
        .bind(id)
        .bind(kb)
        .bind(name)
        .bind(format!("sha-{id}"))
        .bind(format!("file:///{name}"))
        .execute(pool)
        .await?;
    }
    for (id, kb, doc) in [(chunk_a, a, doc_a), (chunk_b, b, doc_b)] {
        sqlx::query(
            "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES (?, ?, ?, 0, 'x')",
        )
        .bind(id)
        .bind(kb)
        .bind(doc)
        .execute(pool)
        .await?;
    }
    for (id, kb) in [(ent_a, a), (ent_b, b)] {
        sqlx::query("INSERT INTO entities (id, kb_id, canonical_name) VALUES (?, ?, 'e')")
            .bind(id)
            .bind(kb)
            .execute(pool)
            .await?;
    }
    for (id, kb, subject) in [(fact_a, a, ent_a), (fact_b, b, ent_b)] {
        sqlx::query(
            "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence) VALUES (?, ?, ?, ?, 0.9)",
        )
        .bind(id)
        .bind(kb)
        .bind(subject)
        .bind(subject)
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "INSERT INTO errata_runs (id, kb_id, document_id) VALUES (?, ?, ?)",
    )
    .bind(run_a)
    .bind(a)
    .bind(doc_a)
    .execute(pool)
    .await?;

    Ok(TwoKbs {
        org,
        a,
        b,
        doc_a,
        doc_b,
        chunk_a,
        chunk_b,
        ent_a,
        fact_a,
        fact_b,
        run_a,
    })
}

async fn cleanup(pool: &MySqlPool, f: &TwoKbs) -> anyhow::Result<()> {
    for kb in [f.a, f.b] {
        // OB 上直接删 kb 触发级联会撞上影子索引触发器（4016），按外键顺序自己清。
        sqlx::query(
            "DELETE FROM fact_evidence WHERE document_id IN
             (SELECT id FROM documents WHERE kb_id = ?)",
        )
        .bind(kb)
        .execute(pool)
        .await?;
        for table in [
            "facts",
            "errata_runs",
            "chunks",
            "documents",
            "entities",
        ] {
            sqlx::query(&format!("DELETE FROM {table} WHERE kb_id = ?"))
                .bind(kb)
                .execute(pool)
                .await?;
        }
        sqlx::query("DELETE FROM knowledge_bases WHERE id = ?")
            .bind(kb)
            .execute(pool)
            .await?;
    }
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(f.org)
        .execute(pool)
        .await?;
    Ok(())
}

fn assert_1644(err: sqlx::Error, expected: &str) {
    let db = err
        .as_database_error()
        .unwrap_or_else(|| panic!("要的是数据库拒绝，拿到的是 {err}"));
    // OB 把 SIGNAL SQLSTATE '45000' 报成 SQLSTATE 45000，数字错误号仍是 1644；
    // sqlx 的 code() 取的是 SQLSTATE，数字号要走 MySqlDatabaseError::number()。
    let number = db
        .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
        .map(|e| e.number());
    assert_eq!(
        number,
        Some(1644),
        "守卫必须用 SIGNAL 1644 拦下：{db}"
    );
    assert!(
        db.message().contains(expected),
        "拦下的原因要说得出来（要含「{expected}」）：{db}"
    );
}

#[tokio::test]
async fn direct_writes_across_kbs_are_rejected_with_1644() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await.context("migrate")?;
    let f = seed(&pool).await.context("seed")?;

    // 跨库证据边（INSERT）
    let err = sqlx::query(
        "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version)
         VALUES (?, ?, 'x', ?, 1)",
    )
    .bind(f.fact_a)
    .bind(f.chunk_b)
    .bind(f.doc_b)
    .execute(&pool)
    .await
    .expect_err("fact_evidence 跨库配对必须被拒");
    assert_1644(err, "across knowledge bases");

    // kb 过户（UPDATE）
    let err = sqlx::query("UPDATE facts SET kb_id = ? WHERE id = ?")
        .bind(f.b)
        .bind(f.fact_a)
        .execute(&pool)
        .await
        .expect_err("facts.kb_id 过户必须被拒");
    assert_1644(err, "kb ownership of facts is immutable");

    // 同表自引用跨库：supersedes 指向别库事实（INSERT 与 UPDATE 各一条）
    let err = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, supersedes, confidence)
         VALUES (?, ?, ?, ?, ?, 0.9)",
    )
    .bind(Uuid::now_v7())
    .bind(f.a)
    .bind(f.ent_a)
    .bind(f.ent_a)
    .bind(f.fact_b)
    .execute(&pool)
    .await
    .expect_err("跨库 supersedes 必须被拒");
    assert_1644(err, "supersede");

    let err = sqlx::query("UPDATE facts SET supersedes = ? WHERE id = ?")
        .bind(f.fact_b)
        .bind(f.fact_a)
        .execute(&pool)
        .await
        .expect_err("跨库 supersedes 更新必须被拒");
    assert_1644(err, "supersede");

    // errata 动作指向别库事实（0142）
    let err = sqlx::query(
        "INSERT INTO errata_actions (id, kb_id, run_id, document_id, action, reason, status, new_fact_id)
         VALUES (?, ?, ?, ?, 'add', 'guard', 'held', ?)",
    )
    .bind(Uuid::now_v7())
    .bind(f.a)
    .bind(f.run_a)
    .bind(f.doc_a)
    .bind(f.fact_b)
    .execute(&pool)
    .await
    .expect_err("errata 动作指向别库事实必须被拒");
    assert_1644(err, "errata action cannot point at a fact from another knowledge base");

    // 同库合法写入不受影响
    sqlx::query(
        "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version)
         VALUES (?, ?, 'ok', ?, 1)",
    )
    .bind(f.fact_a)
    .bind(f.chunk_a)
    .bind(f.doc_a)
    .execute(&pool)
    .await
    .context("同库合法 fact_evidence 写入")?;

    cleanup(&pool, &f).await.context("cleanup")
}