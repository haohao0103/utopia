//! 0061 cut 2 的第一片：人的例子比较现有对齐账本，不额外调用模型。
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{MySqlConnection, MySqlPool};
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

use crate::phrase_bindings::PhraseSignature;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Case {
    pub id: Uuid,
    pub kb_id: Uuid,
    pub statement_id: Uuid,
    pub expected_binding: String,
    pub expected_property_id: Option<Uuid>,
    pub expected_direction: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub origin: String,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_result: Option<serde_json::Value>,
}

pub struct NewCase<'a> {
    pub statement_id: Uuid,
    pub expected_property_id: Option<Uuid>,
    pub expected_direction: Option<&'a str>,
    pub created_by: Uuid,
    pub origin: &'a str,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct CaseView {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub case: Case,
    pub subject_id: Uuid,
    pub subject_label: String,
    pub phrase: String,
    pub object_id: Option<Uuid>,
    pub object_label: Option<String>,
    pub object_value: Option<serde_json::Value>,
    pub expected_property_label: Option<String>,
    pub expected_property_key: Option<String>,
    pub actual_property_label: Option<String>,
    pub actual_property_key: Option<String>,
    pub created_by_label: Option<String>,
}

/// The workbench reads saved results and live source labels without evaluating or writing.
pub async fn views(pool: &MySqlPool, kb_id: Uuid) -> AppResult<Vec<CaseView>> {
    Ok(sqlx::query_as(
        "SELECT c.*, CASE WHEN c.expected_property_id IS NULL THEN 'none' ELSE 'bound' END AS expected_binding,
                f.subject_id, s.canonical_name AS subject_label, f.phrase,
                f.object_id, o.canonical_name AS object_label, f.object_value,
                expected.label AS expected_property_label, expected.key AS expected_property_key,
                actual.label AS actual_property_label, actual.key AS actual_property_key,
                u.display_name AS created_by_label
         FROM ontology_regression_cases c
         JOIN facts f ON f.kb_id=c.kb_id AND f.id=c.statement_id
         JOIN entities s ON s.kb_id=f.kb_id AND s.id=f.subject_id
         LEFT JOIN entities o ON o.kb_id=f.kb_id AND o.id=f.object_id
         LEFT JOIN relation_types expected ON expected.kb_id=c.kb_id AND expected.id=c.expected_property_id
         LEFT JOIN relation_types actual ON actual.kb_id=c.kb_id
           AND actual.id=UUID_TO_BIN((CAST(JSON_UNQUOTE(JSON_EXTRACT(c.last_result, '$.actual_property_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs))
         LEFT JOIN users u ON u.id=c.created_by
         WHERE c.kb_id=? AND f.layer='open' AND f.invalidated_at IS NULL
         ORDER BY c.created_at DESC,c.id",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

pub async fn list(pool: &MySqlPool, kb_id: Uuid) -> AppResult<Vec<Case>> {
    Ok(sqlx::query_as(
        "SELECT c.*, CASE WHEN c.expected_property_id IS NULL THEN 'none' ELSE 'bound' END AS expected_binding
        FROM ontology_regression_cases c WHERE c.kb_id=?
        AND EXISTS(SELECT 1 FROM facts f WHERE f.id=c.statement_id AND f.kb_id=c.kb_id
          AND f.layer='open' AND f.invalidated_at IS NULL) ORDER BY c.created_at DESC,c.id",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

pub async fn get(pool: &MySqlPool, kb_id: Uuid, id: Uuid) -> AppResult<Option<Case>> {
    Ok(
        sqlx::query_as("SELECT *, CASE WHEN expected_property_id IS NULL THEN 'none' ELSE 'bound' END AS expected_binding
            FROM ontology_regression_cases WHERE kb_id=? AND id=?")
            .bind(kb_id)
            .bind(id)
            .fetch_optional(pool)
            .await?,
    )
}

pub async fn add(pool: &MySqlPool, kb_id: Uuid, case: NewCase<'_>) -> AppResult<Uuid> {
    let mut tx = pool.begin().await?;
    let id = add_on(&mut tx, kb_id, case).await?;
    tx.commit().await?;
    Ok(id)
}

/// Adoption calls this in its own transaction so marking a proposal adopted and keeping
/// its examples cannot commit separately. Duplicate requests retain the first actor/origin.
pub async fn add_on(conn: &mut MySqlConnection, kb_id: Uuid, case: NewCase<'_>) -> AppResult<Uuid> {
    if !matches!(
        (case.expected_property_id, case.expected_direction),
        (None, None) | (Some(_), Some("forward" | "reverse"))
    ) {
        return Err(AppError::invalid(
            "bad_case_expectation",
            "A bound expectation needs a property and direction; a none expectation has neither.",
        ));
    }
    if !matches!(case.origin, "adoption" | "person") {
        return Err(AppError::invalid(
            "bad_origin",
            "Origin is adoption or person.",
        ));
    }
    let value: Option<bool> = sqlx::query_scalar(
        "SELECT object_id IS NULL FROM facts
        WHERE kb_id=? AND id=? AND layer='open' AND invalidated_at IS NULL
          AND nullif(TRIM(phrase),'') IS NOT NULL LOCK IN SHARE MODE",
    )
    .bind(kb_id)
    .bind(case.statement_id)
    .fetch_optional(&mut *conn)
    .await?;
    let value = value.ok_or(AppError::NotFound)?;
    if let Some(property) = case.expected_property_id {
        let kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM relation_types WHERE kb_id=? AND id=? LOCK IN SHARE MODE",
        )
        .bind(kb_id)
        .bind(property)
        .fetch_optional(&mut *conn)
        .await?;
        let kind = kind.ok_or(AppError::NotFound)?;
        if value != (kind == "attribute") || (value && case.expected_direction != Some("forward")) {
            return Err(AppError::invalid(
                "bad_property_shape",
                "The property's kind and direction must fit the statement's object.",
            ));
        }
    }
    // DO NOTHING followed by SELECT observes a concurrent inserter after its commit,
    // without turning an idempotent retry into an edit of the original confirmation.
    // OB 没有 RETURNING：INSERT IGNORE 顶替 DO NOTHING，rows_affected = 0 就是撞了键
    let new_id = Uuid::now_v7();
    let res = sqlx::query(
        "INSERT IGNORE INTO ontology_regression_cases
        (id,kb_id,statement_id,expected_property_id,expected_direction,created_by,origin)
        VALUES(?,?,?,?,?,?,?)",
    )
    .bind(new_id)
    .bind(kb_id)
    .bind(case.statement_id)
    .bind(case.expected_property_id)
    .bind(case.expected_direction)
    .bind(case.created_by)
    .bind(case.origin)
    .execute(&mut *conn)
    .await?;
    let inserted: Option<Uuid> = if res.rows_affected() > 0 {
        Some(new_id)
    } else {
        None
    };
    let id = match inserted {
        Some(id) => id,
        None => {
            sqlx::query_scalar(
                "SELECT id FROM ontology_regression_cases WHERE kb_id=? AND statement_id=?
            AND (expected_property_id <=> ?) AND (expected_direction <=> ?)",
            )
            .bind(kb_id)
            .bind(case.statement_id)
            .bind(case.expected_property_id)
            .bind(case.expected_direction)
            .fetch_one(&mut *conn)
            .await?
        }
    };
    // A pre-existing decision is reported at its original time, never as a new model check.
    sqlx::query(&format!(
        "{} AND c.id=? AND c.last_checked_at IS NULL",
        record_sql(false)
    ))
    .bind(kb_id)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(id)
}

// The live statement determines the signature, exactly as production alignment does.
// Comparing a case never changes a binding. Only positive cases retain the human-bound
// exception; a negative case records that disagreement explicitly as a failure.
fn record_sql(fresh: bool) -> String {
    let checked_at = if fresh { "now(6)" } else { "b.decided_at" };
    // OB 没有 UPDATE ... FROM：换 UPDATE ... JOIN。jsonb_build_object 换 JSON_OBJECT，
    // UUID / 时间转文本保持 last_result 的 JSON 形状与 PG 版一致。
    // 布尔要 CAST 成 JSON 再进 JSON_OBJECT：MySQL / OB 的布尔表达式是 TINYINT 0/1，
    // 直接放进 JSON_OBJECT 得到的是数字而不是 true / false（PG 的 jsonb_build_object 没有这层）
    format!("UPDATE ontology_regression_cases c
    JOIN facts f ON f.id=c.statement_id AND f.kb_id=c.kb_id
    JOIN entities s ON s.id=f.subject_id AND s.kb_id=f.kb_id
    LEFT JOIN entities o ON o.id=f.object_id AND o.kb_id=f.kb_id
    JOIN phrase_bindings b ON b.kb_id=f.kb_id
      AND b.phrase=lower(TRIM(REGEXP_REPLACE(f.phrase,'\\\\s+',' ')))
      AND b.subject_type_id <=> s.type_id
      AND b.object_type_id <=> o.type_id
      AND b.object_is_value=(f.object_id IS NULL)
    SET c.last_checked_at={checked_at},
        c.last_result=JSON_OBJECT('passed',IF(coalesce(CASE WHEN c.expected_property_id IS NULL THEN b.status='none'
          ELSE (b.decided_by='person' AND b.status='bound') OR
          (b.status='bound' AND b.relation_type_id=c.expected_property_id AND b.direction=c.expected_direction) END,false),
          CAST('true' AS JSON),CAST('false' AS JSON)),
          'human_bound',IF(c.expected_property_id IS NOT NULL AND b.decided_by='person' AND b.status='bound',
          CAST('true' AS JSON),CAST('false' AS JSON)),
          'conflict',CASE WHEN c.expected_property_id IS NULL AND b.decided_by='person' AND b.status='bound' THEN 'human_binding' END,
          'actual_property_id',BIN_TO_UUID(b.relation_type_id),
          'actual_direction',b.direction,'status',b.status,
          'decided_at',DATE_FORMAT(b.decided_at,'%Y-%m-%dT%H:%i:%s.%f+00:00'))
    WHERE c.kb_id=?
      AND f.layer='open' AND f.invalidated_at IS NULL")
}

pub async fn record_for_signature(
    conn: &mut MySqlConnection,
    kb_id: Uuid,
    sig: &PhraseSignature,
) -> AppResult<()> {
    sqlx::query(&format!(
        "{} AND b.phrase=?
        AND (b.subject_type_id <=> ?) AND (b.object_type_id <=> ?)
        AND b.object_is_value=?",
        record_sql(true)
    ))
    .bind(kb_id)
    .bind(crate::phrase_bindings::normalize(&sig.phrase))
    .bind(sig.subject_type_id)
    .bind(if sig.object_is_value {
        None
    } else {
        sig.object_type_id
    })
    .bind(sig.object_is_value)
    .execute(conn)
    .await?;
    Ok(())
}

/// Capture protected human choices when production skips them, without re-reading cached
/// agent outputs as though they had just been evaluated after an unsuccessful model call.
pub async fn record_human(pool: &MySqlPool, kb_id: Uuid) -> AppResult<()> {
    sqlx::query(&format!("{} AND b.decided_by='person'", record_sql(true)))
        .bind(kb_id)
        .execute(pool)
        .await?;
    Ok(())
}