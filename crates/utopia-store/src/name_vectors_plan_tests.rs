//! 补向量每篇文档都跑一次 `pending`（#1296）：它得以谓词为索引条件走 `facts_live_predicate_idx`，
//! 只读这个库的名字事实。改回 JOIN 时规划器会沿 `facts_kb_id_key` 读整个库。
//!
//! 0071 的清向量每篇身份文档都走一次，不能读完别的文档的证据才挑中这一篇（#1408）。
//!
//! OB 不认 PG 的 `EXPLAIN (ANALYZE, FORMAT JSON)`，也没有 `pg_temp`：这里按同仓库
//! `materialize_plan_tests` 的写法，用 `EXPLAIN` 的输出逐行按 UTF-8 宽容解码，断言
//! 计划文本里出现预期索引名。OB 对 `EXPLAIN` 里的 `?` 占位符按字符串推断类型，
//! 会把二进制主键比较变成 `cast(... as text)` 而退化成全扫，所以这里把 id 按十六进制
//! 字面量嵌进 EXPLAIN，看的是 SQL 形状本身的索引条件。
use super::{DROP_FOR_DOCUMENT_SQL, DROP_FOR_SOURCE_SQL, PENDING_SQL};
use uuid::Uuid;

fn explain_text(plan_lines: Vec<Vec<u8>>) -> String {
    plan_lines
        .iter()
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn hex(id: Uuid) -> String {
    id.simple().to_string().to_uppercase()
}

#[tokio::test]
async fn pending_reads_the_name_facts_through_the_predicate_index() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = crate::test_db::pool(&url).await?;

    let kb = Uuid::now_v7();
    let sql = PENDING_SQL
        .replacen("f.kb_id = ?", &format!("f.kb_id = UNHEX('{}')", hex(kb)), 1)
        .replacen("nr.kb_id = ?", &format!("nr.kb_id = UNHEX('{}')", hex(kb)), 1)
        .replacen(
            "nr.key = ?",
            &format!("nr.key = '{}'", crate::names::KNOWN_AS),
            1,
        )
        .replace("LIMIT ?", "LIMIT 64");

    let plan_lines: Vec<Vec<u8>> = sqlx::query_scalar(&format!("EXPLAIN {sql}"))
        .persistent(false)
        .fetch_all(&pool)
        .await?;
    let plan = explain_text(plan_lines);

    assert!(
        plan.contains("facts_live_predicate_idx"),
        "pending 必须走 facts_live_predicate_idx，got:\n{plan}"
    );
    assert!(
        !plan.contains("facts_kb_id_key"),
        "改回 JOIN 会沿 facts_kb_id_key 读整个库，got:\n{plan}"
    );
    Ok(())
}

#[tokio::test]
async fn dropping_vectors_reads_only_the_selected_documents_evidence() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = crate::test_db::pool(&url).await?;

    let document_sql = DROP_FOR_DOCUMENT_SQL.replace(
        "fe.document_id = ?",
        &format!("fe.document_id = UNHEX('{}')", hex(Uuid::now_v7())),
    );
    let document_plan_lines: Vec<Vec<u8>> = sqlx::query_scalar(&format!("EXPLAIN {document_sql}"))
        .persistent(false)
        .fetch_all(&pool)
        .await?;
    let document_plan = explain_text(document_plan_lines);
    assert!(
        document_plan.contains("fact_evidence_document_idx"),
        "按文档清向量必须沿 fact_evidence_document_idx 只读这篇文档的证据，got:\n{document_plan}"
    );

    let source_sql = DROP_FOR_SOURCE_SQL.replace(
        "d.source_id = ?",
        &format!("d.source_id = UNHEX('{}')", hex(Uuid::now_v7())),
    );
    let source_plan_lines: Vec<Vec<u8>> = sqlx::query_scalar(&format!("EXPLAIN {source_sql}"))
        .persistent(false)
        .fetch_all(&pool)
        .await?;
    let source_plan = explain_text(source_plan_lines);
    assert!(
        source_plan.contains("documents_source_key_idx"),
        "按来源清向量必须沿 documents_source_key_idx 只读这个来源的文档，got:\n{source_plan}"
    );
    assert!(
        source_plan.contains("fact_evidence_document_idx"),
        "再沿 fact_evidence_document_idx 只读这些文档的证据，got:\n{source_plan}"
    );
    Ok(())
}