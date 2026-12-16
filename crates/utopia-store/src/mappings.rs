//! 语义层的「业务概念 → 数据资产」映射（见 `docs/decisions/0011`）。
//!
//! 它从前是一条 `mapped_to` 事实，宾语是塞在 `object_value` 里的一份 JSON。
//! 搬出来的理由写在 `concept_mappings` 的建表注释里，一句话：**它不是关于世界的断言，是配置**。
//!
//! 与账本的区别在这里就能看见：这张表**允许原地改**。`confirm` 改的是
//! 「这条配置生效了没有」，不是「我们对世界的认知变了」——所以它不需要
//! append-only，改之前的那一版进 `concept_mapping_revisions` 留痕即可。

use sqlx::MySqlPool;
use utopia_core::models::{ConceptMapping, MappingRevision};
use utopia_core::{AppError, AppResult, Vector};
use uuid::Uuid;

/// 探索任务提议一条映射。
///
/// **同一个 (概念, 源) 只有一条**，由主键管——从前这条唯一性藏在 `object_value`
/// 内部，数据库看不见，只能靠确认流程显式闭合。
///
/// 已经有人表过态的不覆盖：重跑探索会再次算出被拒绝过的那条，不加这一句
/// 它就被刷回待看，等于每跑一次都把人的否决抹掉一次（`ontology_proposals`
/// 那边踩过同一个坑，见 `ontology_proposals`）。
#[allow(clippy::too_many_arguments)]
pub async fn propose(
    pool: &MySqlPool,
    kb_id: Uuid,
    concept_id: Uuid,
    source: &str,
    table_name: Option<&str>,
    expr: Option<&str>,
    sql: Option<&str>,
    unit: Option<&str>,
    summary: Option<&str>,
    derived: bool,
) -> AppResult<(Uuid, bool)> {
    // **`DO UPDATE ... WHERE` 不满足时 `RETURNING` 一行都不返回。**
    //
    // 这是 Postgres 的实情而不是直觉：条件挡住更新，那一行就不算被这条语句
    // 动过，于是也不出现在 RETURNING 里。测试当场撞上——第二次提议一条已被
    // 拒绝的映射，`fetch_one` 报「no rows returned」。
    //
    // 所以把 id 单独查出来：更新与否是一回事，「这条映射是哪一行」是另一回事。
    //
    // OB 的 ON DUPLICATE KEY UPDATE 不带 WHERE：状态过滤放进 IF，非 proposed 的行把
    // 每列原样赋回，等于没动。**但「算不算写入」读不出 rows_affected**：sqlx 的 MySQL
    // 驱动握手时一定带上 CLIENT_FOUND_ROWS，命中即报一行，原样赋回的那一行也算
    // （`type_bindings` 那边踩过同一个坑）。所以先在同一事务里 FOR UPDATE 读出这一行
    // 的状态：读到的是 proposed（或压根没有这一行）才算写入。行锁一直持到提交，
    // 中间没有人能在这条语句之前把它判掉
    let mut tx = pool.begin().await?;
    let existing: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, status FROM concept_mappings
          WHERE kb_id = ? AND concept_id = ? AND source = ? FOR UPDATE",
    )
    .bind(kb_id)
    .bind(concept_id)
    .bind(source)
    .fetch_optional(&mut *tx)
    .await?;
    let written = match &existing {
        None => true,
        Some((_, status)) => status == "proposed",
    };
    if written {
        sqlx::query(
            "INSERT INTO concept_mappings
                 (id, kb_id, concept_id, source, table_name, expr, `sql`, unit, summary, derived)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON DUPLICATE KEY UPDATE
               table_name = IF(concept_mappings.status = 'proposed', VALUES(table_name), concept_mappings.table_name),
               expr = IF(concept_mappings.status = 'proposed', VALUES(expr), concept_mappings.expr),
               `sql` = IF(concept_mappings.status = 'proposed', VALUES(`sql`), concept_mappings.`sql`),
               unit = IF(concept_mappings.status = 'proposed', VALUES(unit), concept_mappings.unit),
               summary = IF(concept_mappings.status = 'proposed', VALUES(summary), concept_mappings.summary),
               derived = IF(concept_mappings.status = 'proposed', VALUES(derived), concept_mappings.derived),
               updated_at = IF(concept_mappings.status = 'proposed', now(6), concept_mappings.updated_at)",
        )
        .bind(Uuid::now_v7())
        .bind(kb_id)
        .bind(concept_id)
        .bind(source)
        .bind(table_name)
        .bind(expr)
        .bind(sql)
        .bind(unit)
        .bind(summary)
        .bind(derived)
        .execute(&mut *tx)
        .await?;
    }
    let (id,): (Uuid,) = sqlx::query_as(
        "SELECT id FROM concept_mappings
          WHERE kb_id = ? AND concept_id = ? AND source = ?",
    )
    .bind(kb_id)
    .bind(concept_id)
    .bind(source)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    // 插入或刷新了算写入；撞上已确认 / 已拒绝的那一行根本没发语句，写入数为零——
    // 调用方靠这一位区分「进了待看」与「决定还在」
    Ok((id, written))
}

/// 人从零写一条口径（#562）。**落下来就是确认的**：写的人就是表态的人，
/// 不需要再过一遍审。
///
/// 从前这张表只有探索一条来路。一个数据团队手上有自己的指标口径文档，却没有
/// 地方把它填进去——而口径进了问数的提示词，宽表语料从 1/18 到 17/18（#520）。
///
/// 同一个 (概念, 源) 已经有一条时报冲突，而不是悄悄覆盖：那一条可能是探索提的、
/// 人已经确认过的，覆盖等于抹掉一次表态。要改用 `revise`。
/// 探索反过来也盖不掉这条：`propose` 只刷新 `proposed` 的行。
#[allow(clippy::too_many_arguments)]
pub async fn create(
    pool: &MySqlPool,
    kb_id: Uuid,
    concept_id: Uuid,
    source: &str,
    table_name: Option<&str>,
    expr: Option<&str>,
    sql: Option<&str>,
    unit: Option<&str>,
    summary: Option<&str>,
    derived: bool,
    actor: Uuid,
) -> AppResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO concept_mappings
             (id, kb_id, concept_id, source, table_name, expr, `sql`, unit, summary, derived,
              status, decided_by, decided_at, written_by)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'confirmed', ?, now(6), ?)",
    )
    .bind(id).bind(kb_id).bind(concept_id).bind(source).bind(table_name).bind(expr).bind(sql).bind(unit).bind(summary).bind(derived).bind((actor).clone()).bind((actor).clone())
    .execute(pool)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => AppError::Conflict(
            "A definition for this concept on this source already exists; revise it instead".into(),
        ),
        _ => AppError::Db(e),
    })?;
    Ok(id)
}

/// 还等着人表态的。Review 页读它。
pub async fn proposed(
    pool: &MySqlPool,
    kb_id: Uuid,
    limit: i64,
    offset: i64,
) -> AppResult<Vec<ConceptMapping>> {
    Ok(sqlx::query_as(
        "SELECT m.id, m.concept_id, e.canonical_name AS concept_name, m.source,
                m.table_name, m.expr, m.sql, m.unit, m.summary, m.derived, m.status, m.written_by
         FROM concept_mappings m
         JOIN entities e ON e.id = m.concept_id
         WHERE m.kb_id = ? AND m.status = 'proposed'
         ORDER BY e.canonical_name, m.source, m.id
         LIMIT ? OFFSET ?",
    )
    .bind(kb_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?)
}

/// 人确认过的。问数把它们注进 system prompt——**只用确认过的口径**，
/// 而不是每次从 schema 猜。
pub async fn confirmed(pool: &MySqlPool, kb_id: Uuid, limit: i64) -> AppResult<Vec<ConceptMapping>> {
    Ok(sqlx::query_as(
        "SELECT m.id, m.concept_id, e.canonical_name AS concept_name, m.source,
                m.table_name, m.expr, m.sql, m.unit, m.summary, m.derived, m.status, m.written_by
         FROM concept_mappings m
         JOIN entities e ON e.id = m.concept_id
         WHERE m.kb_id = ? AND m.status = 'confirmed'
         ORDER BY e.canonical_name, m.source
         LIMIT ?",
    )
    .bind(kb_id)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// 有人表态了。
///
/// **改状态不删行**：确认发生过、拒绝也发生过。而拒绝留痕还有当下就用得着的
/// 作用——`propose` 的 `WHERE status = 'proposed'` 据此不把它刷回待看。
pub async fn decide(
    pool: &MySqlPool,
    kb_id: Uuid,
    mapping_id: Uuid,
    status: &str,
    actor: Uuid,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE concept_mappings
            SET status = ?, decided_by = ?, decided_at = now(6), updated_at = now(6)
          WHERE id = ? AND kb_id = ?",
    )
    .bind(status).bind(actor).bind(mapping_id).bind(kb_id)
    .execute(pool)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// 改一条确认过的口径。**改之前那一版先进 revisions**——问数回溯历史报表时
/// 要答得出「上季度这个数是怎么算的」。
///
/// 存整版快照而不是差异：读的时候要的就是「当时是什么」，而差异得从头重放
/// 才能回答这个问题。
#[allow(clippy::too_many_arguments)]
pub async fn revise(
    pool: &MySqlPool,
    kb_id: Uuid,
    mapping_id: Uuid,
    table_name: Option<&str>,
    expr: Option<&str>,
    sql: Option<&str>,
    unit: Option<&str>,
    summary: Option<&str>,
    derived: bool,
    actor: Uuid,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    // 整行快照（剔掉 id / kb_id）。OB 没有 to_jsonb：逐列 JSON_OBJECT——
    // 表加一列时这里要跟着补。UUID 转字符串、时间转 ISO 文本，形状与 to_jsonb 对齐；
    // embedding 三列是检索缓存不是口径内容，不进快照
    let before: Option<(serde_json::Value,)> = sqlx::query_as(
        "SELECT JSON_OBJECT(
             'concept_id', BIN_TO_UUID(m.concept_id), 'source', m.source,
             'table_name', m.table_name, 'expr', m.expr, 'sql', m.`sql`,
             'unit', m.unit, 'summary', m.summary, 'derived', m.derived = 1,
             'status', m.status,
             'decided_by', BIN_TO_UUID(m.decided_by),
             'decided_at', DATE_FORMAT(m.decided_at, '%Y-%m-%dT%H:%i:%s.%f+00:00'),
             'created_at', DATE_FORMAT(m.created_at, '%Y-%m-%dT%H:%i:%s.%f+00:00'),
             'updated_at', DATE_FORMAT(m.updated_at, '%Y-%m-%dT%H:%i:%s.%f+00:00'),
             'written_by', BIN_TO_UUID(m.written_by))
           FROM concept_mappings m
          WHERE m.id = ? AND m.kb_id = ?",
    )
    .bind(mapping_id).bind(kb_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((before,)) = before else {
        tx.rollback().await?;
        return Err(AppError::NotFound);
    };
    sqlx::query(
        "INSERT INTO concept_mapping_revisions (id, mapping_id, before, changed_by)
         VALUES (?, ?, ?, ?)",
    )
    .bind(Uuid::now_v7())
    .bind(mapping_id)
    .bind(before)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE concept_mappings
            SET table_name = ?, expr = ?, `sql` = ?, unit = ?, summary = ?,
                derived = ?, updated_at = now(6)
          WHERE id = ? AND kb_id = ?",
    )
    .bind(table_name).bind(expr).bind(sql).bind(unit).bind(summary).bind(derived).bind(mapping_id).bind(kb_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// 数据映射页读的：一页口径，可按状态与关键词筛。
///
/// **`proposed` 与 `confirmed` 那两条查询都不够用**——前者只捞待表态的，
/// 后者是给问数拼 prompt 的（无分页、无筛选、限 30 条）。人要看的是全部，
/// 包括被自己拒绝过的那些：拒绝留了痕，就该看得见，否则「为什么这个概念
/// 没被映射」永远答不上来。
pub async fn page(
    pool: &MySqlPool,
    kb_id: Uuid,
    status: Option<&str>,
    q: Option<&str>,
    limit: i64,
    offset: i64,
) -> AppResult<(Vec<ConceptMapping>, i64)> {
    // 概念名与数据源名都可搜：人记得住的是「GMV」，也可能是「那个接了 orders 的」
    // MySQL 的 ? 是位置绑定：status 出现两次、q 出现四次就各绑那么多次
    const WHERE: &str = "WHERE m.kb_id = ?
           AND (CAST(? AS CHAR) IS NULL OR m.status = ?)
           AND (CAST(? AS CHAR) IS NULL
                OR e.canonical_name LIKE CONCAT('%', CONCAT(?, '%'))
                OR m.source LIKE CONCAT('%', CONCAT(?, '%'))
                OR m.table_name LIKE CONCAT('%', CONCAT(?, '%')))";
    let rows: Vec<ConceptMapping> = sqlx::query_as(&format!(
        "SELECT m.id, m.concept_id, e.canonical_name AS concept_name, m.source,
                m.table_name, m.expr, m.sql, m.unit, m.summary, m.derived, m.status, m.written_by
         FROM concept_mappings m
         JOIN entities e ON e.id = m.concept_id
         {WHERE}
         ORDER BY e.canonical_name, m.source, m.id
         LIMIT ? OFFSET ?"
    ))
    .bind(kb_id)
    .bind(status)
    .bind(status)
    .bind(q)
    .bind(q)
    .bind(q)
    .bind(q)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    let (total,): (i64,) = sqlx::query_as(&format!(
        "SELECT count(*) FROM concept_mappings m
         JOIN entities e ON e.id = m.concept_id {WHERE}"
    ))
    .bind(kb_id)
    .bind(status)
    .bind(status)
    .bind(q)
    .bind(q)
    .bind(q)
    .bind(q)
    .fetch_one(pool)
    .await?;
    Ok((rows, total))
}

/// 每种状态各多少。页面的筛选条要显示计数，分三次查是三次全表扫。
pub async fn status_counts(pool: &MySqlPool, kb_id: Uuid) -> AppResult<(i64, i64, i64)> {
    let row: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(CASE WHEN status = 'proposed' THEN 1 END),
                count(CASE WHEN status = 'confirmed' THEN 1 END),
                count(CASE WHEN status = 'rejected' THEN 1 END)
           FROM concept_mappings WHERE kb_id = ?",
    )
    .bind(kb_id)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

/// 一条口径给检索用的两段文字：嵌入的一段（名字 + 说明 + 单位——问题跟这些对得上），
/// 词面匹配的一段（再加表名与表达式——问题里偶尔直接说列名）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MappingText {
    pub id: Uuid,
    pub concept_name: String,
    pub summary: Option<String>,
    pub unit: Option<String>,
    pub table_name: Option<String>,
    pub expr: Option<String>,
}

impl MappingText {
    pub fn embed_text(&self) -> String {
        let mut s = self.concept_name.clone();
        if let Some(x) = self.summary.as_deref().filter(|x| !x.trim().is_empty()) {
            s.push_str(": ");
            s.push_str(x.trim());
        }
        if let Some(u) = self.unit.as_deref().filter(|u| !u.trim().is_empty()) {
            s.push_str(" (");
            s.push_str(u.trim());
            s.push(')');
        }
        s
    }
    pub fn lexical_text(&self) -> String {
        [
            Some(self.concept_name.as_str()),
            self.summary.as_deref(),
            self.table_name.as_deref(),
            self.expr.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ")
    }
}

/// 确认口径里还没嵌、或嵌的时候文本 / 模型跟现在不一样的（#574），最多 `limit` 条。
/// 与 `ontology::types_needing_embedding` 同一条规则：改了文本或换了模型就重嵌。
/// 有上限是因为补嵌跑在问数的请求路径上：换了嵌入模型之后第一问不该把几百条
/// 一口气嵌完才开口，剩下的下一问接着补
pub async fn needing_embedding(
    pool: &MySqlPool,
    kb_id: Uuid,
    model: &str,
    limit: i64,
) -> AppResult<Vec<MappingText>> {
    let rows: Vec<MappingText> = sqlx::query_as(
        "SELECT m.id, e.canonical_name AS concept_name, m.summary, m.unit, m.table_name, m.expr
           FROM concept_mappings m
           JOIN entities e ON e.id = m.concept_id
          WHERE m.kb_id = ? AND m.status = 'confirmed'
            AND (m.embedding IS NULL OR NOT (m.embedded_model <=> ?))
          ORDER BY m.id
          LIMIT ?",
    )
    .bind(kb_id)
    .bind(model)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    // 文本变了的也要重嵌。SQL 里拼这段文字要把 `embed_text` 抄一遍，
    // 两处迟早不一样，所以拉回来在 Rust 里比
    let stale_text: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT m.id FROM concept_mappings m
          WHERE m.kb_id = ? AND m.status = 'confirmed'
            AND m.embedding IS NOT NULL AND m.embedded_model = ?",
    )
    .bind(kb_id)
    .bind(model)
    .fetch_all(pool)
    .await?;
    let mut out = rows;
    if !stale_text.is_empty() {
        let ids: Vec<Uuid> = stale_text.into_iter().map(|(id,)| id).collect();
        let current: Vec<MappingText> = sqlx::query_as(
            "SELECT m.id, e.canonical_name AS concept_name, m.summary, m.unit, m.table_name, m.expr
               FROM concept_mappings m JOIN entities e ON e.id = m.concept_id
              WHERE m.id IN (SELECT UUID_TO_BIN(_j.v) FROM JSON_TABLE(CAST(? AS JSON), '$[*]' COLUMNS (v VARCHAR(36) PATH '$')) _j)",
        )
        .bind(crate::json_array(&&ids))
        .fetch_all(pool)
        .await?;
        let embedded: std::collections::HashMap<Uuid, Option<String>> =
            sqlx::query_as::<_, (Uuid, Option<String>)>(
                "SELECT id, embedded_text FROM concept_mappings WHERE id IN (SELECT UUID_TO_BIN(_j.v) FROM JSON_TABLE(CAST(? AS JSON), '$[*]' COLUMNS (v VARCHAR(36) PATH '$')) _j)",
            )
            .bind(crate::json_array(&&ids))
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
        for t in current {
            let was = embedded.get(&t.id).cloned().flatten();
            if was.as_deref() != Some(t.embed_text().as_str()) {
                out.push(t);
            }
        }
    }
    out.truncate(limit.max(0) as usize);
    Ok(out)
}

/// 写回向量，连同嵌的是哪段文字、哪个模型。
pub async fn set_embeddings(
    pool: &MySqlPool,
    model: &str,
    items: &[(MappingText, Vec<f32>)],
) -> AppResult<()> {
    for (t, v) in items {
        sqlx::query(
            "UPDATE concept_mappings
                SET embedding = ?, embedded_model = ?, embedded_text = ?
              WHERE id = ?",
        )
        .bind(Vector::from(v.clone())).bind(model).bind(t.embed_text()).bind(t.id)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// 向量一路：离问题最近的确认口径。只比同一个模型嵌出来的行——换过模型、还没重嵌的
/// 不参与：维度碰巧相同时两个模型的空间也对不上，比出来的近远是假的。维度不同的
/// 再多挡一道，免得 OB 在维度不一致的向量上报错
pub async fn vector_search(
    pool: &MySqlPool,
    kb_id: Uuid,
    model: &str,
    embedding: &[f32],
    limit: i64,
) -> AppResult<Vec<Uuid>> {
    let q = Vector::from(embedding.to_vec());
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM concept_mappings
          WHERE kb_id = ? AND status = 'confirmed' AND embedding IS NOT NULL
            AND embedded_model = ?
            AND vector_dims(embedding) = vector_dims(?)
          ORDER BY cosine_distance(embedding, ?)
          LIMIT ?",
    )
    .bind(kb_id).bind(model).bind(&q).bind(&q).bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// 全部确认口径的文字，词面一路在 Rust 里打分——一个库几十到几百条，
/// 拉回来比在 SQL 里做中文分词便宜得多，也不用 pg_trgm
pub async fn confirmed_texts(pool: &MySqlPool, kb_id: Uuid) -> AppResult<Vec<MappingText>> {
    Ok(sqlx::query_as(
        "SELECT m.id, e.canonical_name AS concept_name, m.summary, m.unit, m.table_name, m.expr
           FROM concept_mappings m JOIN entities e ON e.id = m.concept_id
          WHERE m.kb_id = ? AND m.status = 'confirmed'",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

/// 按 id 取回口径，**保持给定的顺序**——顺序是检索排出来的，提示词里靠前的先被读
pub async fn by_ids(pool: &MySqlPool, kb_id: Uuid, ids: &[Uuid]) -> AppResult<Vec<ConceptMapping>> {
    let rows: Vec<ConceptMapping> = sqlx::query_as(
        "SELECT m.id, m.concept_id, e.canonical_name AS concept_name, m.source,
                m.table_name, m.expr, m.sql, m.unit, m.summary, m.derived, m.status, m.written_by
           FROM concept_mappings m JOIN entities e ON e.id = m.concept_id
          WHERE m.kb_id = ? AND m.id IN (SELECT UUID_TO_BIN(_j.v) FROM JSON_TABLE(CAST(? AS JSON), '$[*]' COLUMNS (v VARCHAR(36) PATH '$')) _j)",
    )
    .bind(kb_id).bind(crate::json_array(&ids))
    .fetch_all(pool)
    .await?;
    let mut by_id: std::collections::HashMap<Uuid, ConceptMapping> =
        rows.into_iter().map(|m| (m.id, m)).collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

/// 一条口径改过几次、每次改之前是什么样。
///
/// `revise` 从建表起就在写 `concept_mapping_revisions`，而**在此之前没有任何
/// 地方读它**——留痕留了个寂寞。0006 说留痕是为了「问数回溯历史报表时答得出
/// 『上季度这个数是怎么算的』」，那就得有人看得见。
pub async fn revisions(
    pool: &MySqlPool,
    kb_id: Uuid,
    mapping_id: Uuid,
) -> AppResult<Vec<MappingRevision>> {
    // kb_id 走 JOIN 校验归属：revisions 表自己没有 kb_id，
    // 不校验就能拿别的库的口径历史
    Ok(sqlx::query_as(
        "SELECT r.id, r.before, u.display_name AS changed_by_name, r.changed_at
           FROM concept_mapping_revisions r
           JOIN concept_mappings m ON m.id = r.mapping_id
           LEFT JOIN users u ON u.id = r.changed_by
          WHERE r.mapping_id = ? AND m.kb_id = ?
          ORDER BY r.changed_at DESC
          LIMIT 50",
    )
    .bind(mapping_id).bind(kb_id)
    .fetch_all(pool)
    .await?)
}