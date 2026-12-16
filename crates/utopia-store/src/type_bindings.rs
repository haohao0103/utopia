//! 类别词绑到类的账本侧（0044 决定 3–4 的第一片，见 0065）。
//!
//! 开放抽取只记文档自己的类别词（`entities.specific_type`），不选类。这里做三件事：
//! 数出一个库里有哪些类别词、各带什么例子与关系短语（签名）；记下每个类别词判成了
//! 什么（绑定）并判哪些过期了；把绑上的类写到该类别词下的实体上（`type_source =
//! 'aligned'`），或者在没有类对得上时按老流程提成「建议加类」。判定本身——问模型、
//! 两票一致才绑——在 server 的 `type_alignment` 里，这里不认识模型。
//!
//! 类别词在 Rust 与 SQL 两侧用同一种归一：空白折成一个空格、去两端、小写。
//! [`normalize`] 与 [`KIND_WORD_SQL`] 必须说同一件事，否则 `signatures` 数出来的词
//! `apply` 找不着。
//!
//! 代理的判定记下它看到的输入（`basis`，0053 的类别词那一半，#795）：给模型看的每个
//! 候选类的 id、`updated_at` 与祖先闭包（[`ClassSnapshot::basis`]）。过期 = 按现在的类
//! 重算出来的指纹对不上，不再比时刻——判定写在模型答完之后，答题期间改的定义时间戳
//! 看不见，父边的增删也不碰 `updated_at`。写判定时在同一事务里再算一遍，对不上的回复
//! 不收（[`decide_and_apply_if_current`]）。

use chrono::{DateTime, Utc};
use sqlx::{Executor, MySqlPool, MySql, Transaction};
use std::collections::HashMap;
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

/// SQL 侧的归一：与 [`normalize`] 一致。`$col` 由调用处替换成列名。
/// OB 的 REGEXP_REPLACE 默认全局替换，没有 'g' 旗；btrim 换 TRIM；
/// 返回 LONGTEXT（binary），CAST 回 CHAR 才能解码成 String。
/// CAST 出来的 CHAR 带连接排序规则，跟 utf8mb4_0900_as_cs 的列比会报 1267，显式指定
const KIND_WORD_SQL: &str =
    "CAST(lower(TRIM(REGEXP_REPLACE($col, '\\\\s+', ' '))) AS CHAR(1024)) COLLATE utf8mb4_0900_as_cs";

fn kind_word_sql(col: &str) -> String {
    KIND_WORD_SQL.replace("$col", col)
}

/// 归一一个类别词：空白折成一个空格、去两端、小写。"Company " 与 "company" 是一个词。
pub fn normalize(kind_word: &str) -> String {
    kind_word
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// 一个类别词的签名：判它该绑到哪个类时给模型看的全部。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct KindWordSignature {
    /// 归一过的词
    pub kind_word: String,
    /// 文档里见过的写法（最多 3 个，按出现次数）
    #[sqlx(json)]
    pub words: Vec<String>,
    /// 这个词下活着的实体数
    pub count: i64,
    /// 例名（最多 3 个，有名字的在前，再按创建先后）
    #[sqlx(json)]
    pub examples: Vec<String>,
    /// 以这些实体为主语的开放陈述里最常见的关系短语（最多 3 个）
    #[sqlx(json)]
    pub phrases: Vec<String>,
}

/// 库里每个 distinct 的类别词：活着的（`merged_into` 空）、带类别词的实体。
pub async fn signatures<'e>(
    pool: impl Executor<'e, Database = MySql>,
    kb_id: Uuid,
) -> AppResult<Vec<KindWordSignature>> {
    let sql = format!(
        "WITH live AS (
             SELECT e.id, e.canonical_name, e.description, e.created_at,
                    CAST(TRIM(REGEXP_REPLACE(e.specific_type, '\\\\s+', ' ')) AS CHAR(1024)) AS spelling,
                    {kind} AS kind_word
             FROM entities e
             WHERE e.kb_id = ? AND e.merged_into IS NULL
               AND e.specific_type IS NOT NULL AND TRIM(e.specific_type) <> ''
         ),
         -- 写法、例名、关系短语的前 3 个各在一趟里聚出来。从前每个词各跑三个关联子查询，
         -- 每个都把全部实体（短语那个还连着陈述）重扫一遍，耗时随库的大小平方增长（#1096）
         example_ranked AS (
             SELECT kind_word, canonical_name,
                    row_number() OVER (PARTITION BY kind_word
                        ORDER BY (description IS NOT NULL) DESC, created_at, id) AS rn
             FROM live
         ),
         grouped AS (
             SELECT kind_word, count(*) AS count,
                    JSON_ARRAYAGG(CASE WHEN rn <= 3 THEN JSON_OBJECT('rn', rn, 'v', canonical_name) END) AS examples
             FROM example_ranked GROUP BY kind_word
         ),
         spellings AS (
             SELECT kind_word, spelling,
                    row_number() OVER (PARTITION BY kind_word ORDER BY count(*) DESC, spelling) AS rn
             FROM live GROUP BY kind_word, spelling
         ),
         words AS (
             SELECT kind_word, JSON_ARRAYAGG(JSON_OBJECT('rn', rn, 'v', spelling)) AS words
             FROM spellings WHERE rn <= 3 GROUP BY kind_word
         ),
         phrase_counts AS (
             SELECT l.kind_word, f.phrase,
                    row_number() OVER (PARTITION BY l.kind_word ORDER BY count(*) DESC, f.phrase) AS rn
             FROM facts f JOIN live l ON l.id = f.subject_id
             WHERE f.kb_id = ? AND f.layer = 'open' AND f.invalidated_at IS NULL
               AND f.phrase IS NOT NULL
             GROUP BY l.kind_word, f.phrase
         ),
         phrases AS (
             SELECT kind_word, JSON_ARRAYAGG(JSON_OBJECT('rn', rn, 'v', phrase)) AS phrases
             FROM phrase_counts WHERE rn <= 3 GROUP BY kind_word
         )
         SELECT g.kind_word,
                g.count,
                coalesce(w.words, CAST('[]' AS JSON)) AS words,
                g.examples,
                coalesce(p.phrases, CAST('[]' AS JSON)) AS phrases
         FROM grouped g
         LEFT JOIN words w ON w.kind_word = g.kind_word
         LEFT JOIN phrases p ON p.kind_word = g.kind_word
         ORDER BY g.count DESC, g.kind_word",
        kind = kind_word_sql("e.specific_type")
    );
    let rows: Vec<SignatureRow> = sqlx::query_as(&sql)
        .bind(kb_id)
        .bind(kb_id)
        .fetch_all(pool)
        .await?;
    rows.into_iter().map(SignatureRow::into_signature).collect()
}

/// `signatures` 的原始行：三个数组是带 rn 的对象数组（OB 聚合不保序），顺序在这里还原。
#[derive(sqlx::FromRow)]
struct SignatureRow {
    kind_word: String,
    count: i64,
    words: sqlx::types::Json<Vec<serde_json::Value>>,
    examples: sqlx::types::Json<Vec<Option<serde_json::Value>>>,
    phrases: sqlx::types::Json<Vec<serde_json::Value>>,
}

impl SignatureRow {
    fn into_signature(self) -> AppResult<KindWordSignature> {
        fn ordered(items: Vec<Option<serde_json::Value>>) -> Vec<String> {
            let mut items: Vec<serde_json::Value> = items.into_iter().flatten().collect();
            items.sort_by_key(|o| o["rn"].as_i64().unwrap_or(0));
            items
                .into_iter()
                .filter_map(|o| o["v"].as_str().map(str::to_string))
                .collect()
        }
        Ok(KindWordSignature {
            kind_word: self.kind_word,
            words: ordered(self.words.0.into_iter().map(Some).collect()),
            count: self.count,
            examples: ordered(self.examples.0),
            phrases: ordered(self.phrases.0.into_iter().map(Some).collect()),
        })
    }
}

/// 一个类别词判成了什么。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Binding {
    pub kind_word: String,
    /// `status = 'bound'` 时有值
    pub type_id: Option<Uuid>,
    /// bound / none / undecided
    pub status: String,
    pub decided_at: DateTime<Utc>,
    /// agent / person
    pub decided_by: String,
    /// 代理判定时输入的指纹（[`ClassSnapshot::basis`]）。人的判定不带——人不按指纹重判；
    /// 这一列出现之前的代理判定也为空，各重判一次
    pub basis: Option<String>,
}

/// 库里全部绑定，按词序。
pub async fn bindings<'e>(
    pool: impl Executor<'e, Database = MySql>,
    kb_id: Uuid,
) -> AppResult<Vec<Binding>> {
    Ok(sqlx::query_as(
        "SELECT kind_word, type_id, status, decided_at, decided_by, basis
         FROM type_bindings WHERE kb_id = ? ORDER BY kind_word",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

/// 一个库此刻的类：每个类的 `updated_at` 与直接父类。判定的指纹从它算——开跑时在调模型
/// 之前的快照事务里读一份，写判定时在写的事务里再读一份，两份算出来不一样就是答题
/// 期间候选类变了
#[derive(Debug, Clone, Default)]
pub struct ClassSnapshot {
    versions: HashMap<Uuid, DateTime<Utc>>,
    parents: HashMap<Uuid, Vec<Uuid>>,
}

/// 读一个库的 [`ClassSnapshot`]。
pub async fn class_snapshot<'e>(
    pool: impl Executor<'e, Database = MySql>,
    kb_id: Uuid,
) -> AppResult<ClassSnapshot> {
    let rows: Vec<(Uuid, DateTime<Utc>, sqlx::types::Json<Vec<Uuid>>)> = sqlx::query_as(
        "SELECT t.id, t.updated_at,
                COALESCE((SELECT JSON_ARRAYAGG(BIN_TO_UUID(p.parent_id))
                            FROM entity_type_parents p WHERE p.child_id = t.id), JSON_ARRAY())
         FROM entity_types t WHERE t.kb_id = ?",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    let mut snapshot = ClassSnapshot::default();
    for (id, at, parents) in rows {
        snapshot.versions.insert(id, at);
        snapshot.parents.insert(id, parents.0);
    }
    Ok(snapshot)
}

impl ClassSnapshot {
    /// 一个类别词判定的指纹：给模型看的每个候选类的 id、`updated_at` 与祖先闭包。
    /// 候选的先后不算（第二票本来就倒着给）；候选已经不在了记成 gone，同样算变了。
    /// 父边的增删不碰 `updated_at`，所以闭包要单独算进来。
    pub fn basis(&self, candidates: &[Uuid]) -> String {
        let mut parts: Vec<String> = candidates
            .iter()
            .map(|id| match self.versions.get(id) {
                Some(at) => {
                    let up: Vec<String> = self.ancestors(*id).iter().map(Uuid::to_string).collect();
                    format!("{id}@{}^{}", at.to_rfc3339(), up.join(","))
                }
                None => format!("{id}@gone"),
            })
            .collect();
        parts.sort();
        parts.dedup();
        fingerprint(&parts.join(";"))
    }

    /// 一个类的全部祖先（不含自己），排好序。多继承与菱形按并集走，同一个祖先只进一次；
    /// 编辑器不允许环，见过就不再走，万一有环也走得完
    fn ancestors(&self, id: Uuid) -> Vec<Uuid> {
        let mut seen: Vec<Uuid> = Vec::new();
        let mut stack: Vec<Uuid> = self.parents.get(&id).cloned().unwrap_or_default();
        while let Some(p) = stack.pop() {
            if p == id || seen.contains(&p) {
                continue;
            }
            seen.push(p);
            if let Some(up) = self.parents.get(&p) {
                stack.extend_from_slice(up);
            }
        }
        seen.sort();
        seen
    }
}

/// 与 `phrase_bindings::basis_of` 同一个哈希：FNV-1a 64 位。只是缓存失效的键，不是安全
/// 用途，不值得为它拉一个哈希依赖；也不去动那边——那边的值一变，全部短语判定都得重判
fn fingerprint(text: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// 不再成立的绑定：绑到的类在判定之后改过；或判成 none / undecided 之后库里有类
/// 新建或修改。负向判定没有选中的类，已有类的新定义也可能让它对得上。
/// 绑到的类被删了的，行已随级联消失，这里不会出现。
///
/// 对齐的 worker 已不读它：时间戳看不见模型答题期间的编辑（#795），过期改按指纹判
/// （[`ClassSnapshot::basis`]）。留着给只要粗信号的调用方。
pub async fn stale(pool: &MySqlPool, kb_id: Uuid) -> AppResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT b.kind_word
         FROM type_bindings b
         LEFT JOIN entity_types t ON t.id = b.type_id
         WHERE b.kb_id = ?
           AND ((b.status = 'bound' AND t.updated_at > b.decided_at)
                OR (b.status IN ('none', 'undecided')
                    AND b.decided_at < (SELECT max(updated_at) FROM entity_types
                                        WHERE kb_id = ?)))
         ORDER BY b.kind_word",
    )
    .bind((kb_id).clone()).bind((kb_id).clone())
    .fetch_all(pool)
    .await?)
}

/// 记下一个类别词的判定（有则改）。返回是否写入了。
///
/// **人的判定不被代理覆盖**：已有行是人判的而这次是代理，原样留着、返回 false。
/// 反过来人可以改代理的。`words` 传空时保留已有的写法——人在界面上拍板时手里
/// 未必有签名。这里写下的判定不带指纹：代理的判定走 [`decide_and_apply_if_current`]。
#[allow(clippy::too_many_arguments)]
pub async fn decide(
    pool: &MySqlPool,
    kb_id: Uuid,
    kind_word: &str,
    words: &[String],
    type_id: Option<Uuid>,
    status: &str,
    votes: &serde_json::Value,
    decided_by: &str,
) -> AppResult<bool> {
    // 判定与读回它的结果放同一事务：读回要在同一把锁里看，见 decide_with_basis
    let mut tx = pool.begin().await?;
    let written = decide_with_basis(
        &mut tx, kb_id, kind_word, words, type_id, status, votes, decided_by, None,
    )
    .await?;
    tx.commit().await?;
    Ok(written)
}

#[allow(clippy::too_many_arguments)]
async fn decide_with_basis(
    connection: &mut sqlx::MySqlConnection,
    kb_id: Uuid,
    kind_word: &str,
    words: &[String],
    type_id: Option<Uuid>,
    status: &str,
    votes: &serde_json::Value,
    decided_by: &str,
    basis: Option<&str>,
) -> AppResult<bool> {
    if !matches!(status, "bound" | "none" | "undecided") {
        return Err(AppError::Validation(format!(
            "unknown binding status {status:?}"
        )));
    }
    if (status == "bound") != type_id.is_some() {
        return Err(AppError::Validation(
            "a bound kind word needs a class and an unbound one must not have one".into(),
        ));
    }
    if !matches!(decided_by, "agent" | "person") {
        return Err(AppError::Validation(format!(
            "unknown decider {decided_by:?}"
        )));
    }
    let kind_word = normalize(kind_word);
    if kind_word.is_empty() {
        return Err(AppError::Validation(
            "an empty kind word binds nothing".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO type_bindings
             (id, kb_id, kind_word, words, type_id, status, votes, decided_at, decided_by, basis)
         VALUES (?, ?, ?, ?, ?, ?, ?, now(6), ?, ?)
         ON DUPLICATE KEY UPDATE
            words = CASE WHEN JSON_LENGTH(VALUES(words)) = 0
                         THEN type_bindings.words
                         WHEN type_bindings.decided_by = 'person' AND VALUES(decided_by) = 'agent'
                         THEN type_bindings.words
                         ELSE VALUES(words) END,
            type_id = CASE WHEN type_bindings.decided_by = 'person' AND VALUES(decided_by) = 'agent'
                           THEN type_bindings.type_id ELSE VALUES(type_id) END,
            status = CASE WHEN type_bindings.decided_by = 'person' AND VALUES(decided_by) = 'agent'
                          THEN type_bindings.status ELSE VALUES(status) END,
            votes = CASE WHEN type_bindings.decided_by = 'person' AND VALUES(decided_by) = 'agent'
                         THEN type_bindings.votes ELSE VALUES(votes) END,
            decided_at = CASE WHEN type_bindings.decided_by = 'person' AND VALUES(decided_by) = 'agent'
                              THEN type_bindings.decided_at ELSE now(6) END,
            decided_by = CASE WHEN type_bindings.decided_by = 'person' AND VALUES(decided_by) = 'agent'
                              THEN type_bindings.decided_by ELSE VALUES(decided_by) END,
            basis = CASE WHEN type_bindings.decided_by = 'person' AND VALUES(decided_by) = 'agent'
                         THEN type_bindings.basis ELSE VALUES(basis) END",
    )
    .bind(Uuid::now_v7())
    .bind(kb_id)
    .bind(&kind_word)
    .bind(crate::json_array(words))
    .bind(type_id)
    .bind(status)
    .bind(votes)
    .bind(decided_by)
    .bind(basis)
    .execute(&mut *connection)
    .await?;
    // 这条 upsert 写没写进去，不能看 rows_affected：OB 走二进制协议时，一行被
    // ON DUPLICATE KEY UPDATE 命中、每个 CASE 又都把旧值原样留下（代理撞上人的判定），
    // 它照样报「影响了一行」。读回这一行的判定者才说得清：写进去的必然是这次判的人。
    // 行此刻被这条语句锁着，读回看到的就是它自己写的。
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT decided_by FROM type_bindings WHERE kb_id = ? AND kind_word = ?",
    )
    .bind(kb_id)
    .bind(&kind_word)
    .fetch_optional(&mut *connection)
    .await?;
    Ok(stored.as_deref() == Some(decided_by))
}

/// Store a decision and its entity projection in one transaction.
/// The binding row stays locked until the projection is written, so an older
/// agent cannot apply its class after a person's newer decision has committed.
/// A rejected agent decision changes neither the binding nor the entities.
#[allow(clippy::too_many_arguments)]
pub async fn decide_and_apply(
    pool: &MySqlPool,
    kb_id: Uuid,
    kind_word: &str,
    words: &[String],
    type_id: Option<Uuid>,
    status: &str,
    votes: &serde_json::Value,
    decided_by: &str,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let written = write_decision_and_projection(
        &mut tx, kb_id, kind_word, words, type_id, status, votes, decided_by, None,
    )
    .await?;
    tx.commit().await?;
    Ok(written)
}

/// What became of an agent decision offered to [`decide_and_apply_if_current`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acceptance {
    /// The decision and its projection are written, with the basis.
    Written,
    /// A person decided this kind word; the agent's answer does not replace it.
    KeptPerson,
    /// The candidate classes changed while the model was answering. The answer
    /// is about inputs that no longer exist, so nothing is written.
    Moved,
}

/// Accept an agent decision only for the inputs it actually read (#795).
///
/// `basis` is what the run computed from its snapshot before calling the model.
/// The candidate classes are locked `FOR SHARE` before the binding row is written:
/// a class delete takes the class row first and then cascades to the binding, so
/// taking them in the same order cannot deadlock with it. The basis is then
/// recomputed from the rows as they are now; a mismatch means the model answered
/// about a definition or hierarchy that has since changed, and nothing is written.
///
/// A parent edge or a new class committed after this check is not blocked. The
/// stored basis then no longer matches the current inputs, so the next run finds
/// the decision stale and asks again.
#[allow(clippy::too_many_arguments)]
pub async fn decide_and_apply_if_current(
    pool: &MySqlPool,
    kb_id: Uuid,
    kind_word: &str,
    words: &[String],
    type_id: Option<Uuid>,
    status: &str,
    votes: &serde_json::Value,
    basis: &str,
    candidates: &[Uuid],
) -> AppResult<Acceptance> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "SELECT id FROM entity_types WHERE kb_id = ? AND id IN (SELECT UUID_TO_BIN(_j.v) FROM JSON_TABLE(CAST(? AS JSON), '$[*]' COLUMNS (v VARCHAR(36) PATH '$')) _j) ORDER BY id LOCK IN SHARE MODE",
    )
    .bind(kb_id).bind(crate::json_array(&candidates))
    .fetch_all(&mut *tx)
    .await?;
    if class_snapshot(&mut *tx, kb_id).await?.basis(candidates) != basis {
        tx.rollback().await?;
        return Ok(Acceptance::Moved);
    }
    let written = write_decision_and_projection(
        &mut tx,
        kb_id,
        kind_word,
        words,
        type_id,
        status,
        votes,
        "agent",
        Some(basis),
    )
    .await?;
    tx.commit().await?;
    Ok(if written {
        Acceptance::Written
    } else {
        Acceptance::KeptPerson
    })
}

/// The review request may wait briefly for a concurrent writer, but must not
/// pin a connection indefinitely. This is per lock acquisition, not a request
/// deadline, and does not change the background aligner's waiting policy.
///
/// The decision, its projection and the phrase alignment it makes necessary
/// commit together: a changed class moves the phrase signatures of every entity
/// under this kind word, and a job queued after the commit could be lost with
/// the process in between.
pub async fn decide_and_apply_human(
    pool: &MySqlPool,
    kb_id: Uuid,
    kind_word: &str,
    type_id: Option<Uuid>,
    votes: &serde_json::Value,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let result = async {
        // OB 没有 SET LOCAL lock_timeout：会话级变量，用完恢复（见 locks）
        let old = crate::locks::set_lock_timeout(&mut *tx, 2_000_000).await?;
        let written = async {
            let written =
                decide_and_apply_human_tx(&mut tx, kb_id, kind_word, type_id, votes).await?;
            if written {
                crate::jobs::enqueue_unless_queued_tx(
                    &mut tx,
                    "align_phrases",
                    serde_json::json!({ "kb_id": kb_id }),
                )
                .await?;
            }
            Ok::<bool, AppError>(written)
        }
        .await;
        crate::locks::restore_lock_timeout(&mut *tx, old).await;
        written
    }
    .await;
    match result {
        Ok(written) => {
            tx.commit().await?;
            Ok(written)
        }
        Err(error) => {
            // Finish rollback before returning a retryable response or reusing
            // the connection. Preserve both errors if cleanup itself fails.
            if let Err(rollback) = tx.rollback().await {
                return Err(AppError::Other(anyhow::Error::new(error).context(format!(
                    "rolling back human kind-word decision: {rollback}"
                ))));
            }
            Err(busy_on_lock_timeout(error))
        }
    }
}

/// A person's decision and its entity projection, written as [`decide_and_apply_human`]
/// writes them but on the caller's transaction, so they commit or roll back with the
/// caller's other writes. The caller queues the phrase alignment the changed classes
/// need in the same transaction, and sets its own lock timeout and maps it with
/// [`busy_on_lock_timeout`].
pub async fn decide_and_apply_human_tx(
    tx: &mut Transaction<'_, MySql>,
    kb_id: Uuid,
    kind_word: &str,
    type_id: Option<Uuid>,
    votes: &serde_json::Value,
) -> AppResult<bool> {
    write_decision_and_projection(
        tx,
        kb_id,
        kind_word,
        &[],
        type_id,
        if type_id.is_some() { "bound" } else { "none" },
        votes,
        "person",
        None,
    )
    .await
}

/// A lock wait that ran out (OB 1205 under `ob_trx_lock_timeout`) or a deadlock
/// (OB 1213) means another operation is updating the kind word: answer the
/// retryable 409 the review page knows.
pub fn busy_on_lock_timeout(error: AppError) -> AppError {
    if crate::locks::is_lock_timeout(&error) || crate::locks::is_deadlock(&error) {
        return AppError::CodedConflict {
            code: "alignment_busy",
            message:
                "This kind word is being updated by another operation. Please try again shortly."
                    .into(),
        };
    }
    error
}

#[allow(clippy::too_many_arguments)]
async fn write_decision_and_projection(
    connection: &mut sqlx::MySqlConnection,
    kb_id: Uuid,
    kind_word: &str,
    words: &[String],
    type_id: Option<Uuid>,
    status: &str,
    votes: &serde_json::Value,
    decided_by: &str,
    basis: Option<&str>,
) -> AppResult<bool> {
    let written = decide_with_basis(
        &mut *connection,
        kb_id,
        kind_word,
        words,
        type_id,
        status,
        votes,
        decided_by,
        basis,
    )
    .await?;
    if written {
        match type_id {
            Some(id) => {
                apply(&mut *connection, kb_id, kind_word, id).await?;
            }
            None => {
                unapply(&mut *connection, kb_id, kind_word).await?;
            }
        }
    }
    Ok(written)
}

/// 把绑上的类写到这个类别词下每个活着的、人没定过类的实体上。返回改动数。
///
/// 已在这个类上的不算改动（`IS DISTINCT FROM`：`type_id` 可能是 NULL）。有了类，
/// 「建议加类」就不再是建议，`proposed_type` 一并清掉——否则本体页会继续为一个
/// 已经有类的词喊着要建类。
pub async fn apply<'e>(
    pool: impl Executor<'e, Database = MySql>,
    kb_id: Uuid,
    kind_word: &str,
    type_id: Uuid,
) -> AppResult<u64> {
    let sql = format!(
        "UPDATE entities
            SET type_id = ?, type_source = 'aligned', proposed_type = NULL, updated_at = now(6)
          WHERE kb_id = ? AND merged_into IS NULL AND type_source <> 'human'
            AND specific_type IS NOT NULL AND {kind} = ?
            AND NOT (type_id <=> ?)",
        kind = kind_word_sql("specific_type")
    );
    // type_id 出现两次，绑两次
    let res = sqlx::query(&sql)
        .bind(type_id)
        .bind(kb_id)
        .bind(normalize(kind_word))
        .bind(type_id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

/// 绑定变成 none 或失效时：按它对齐上去的实体失去那个类。只动 `aligned` 的行——
/// 抽取判的、引擎猜的、人拍的都不是这条绑定给的。返回改动数。
pub async fn unapply<'e>(
    pool: impl Executor<'e, Database = MySql>,
    kb_id: Uuid,
    kind_word: &str,
) -> AppResult<u64> {
    let sql = format!(
        "UPDATE entities
            SET type_id = NULL, type_source = 'extracted', updated_at = now(6)
          WHERE kb_id = ? AND merged_into IS NULL AND type_source = 'aligned'
            AND specific_type IS NOT NULL AND {kind} = ?",
        kind = kind_word_sql("specific_type")
    );
    let res = sqlx::query(&sql)
        .bind(kb_id)
        .bind(normalize(kind_word))
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

/// 把库里每条绑上的类补到它的类别词下还不在那个类上的实体上。返回改动数。
///
/// [`apply`] 只在判定落下那一刻投影一次，之后建的实体它看不见。抽取开抽时读一次
/// 绑定表（`bound_map`），一篇文档抽到一半时「公司」才绑上企业类，这篇后半建的公司
/// 就落成没有类的实体；几篇并发上传时第一篇的判定对其余几篇都是「抽到一半」。没有类
/// 的主语进不了任何声明了定义域的属性的候选，它的属性陈述全判成「无」——四篇测试
/// 文档里表格那篇的六条注册资本、成立时间、员工人数就是这么丢的（2026-10-22）。
///
/// 每篇抽完、每轮类别词对齐开跑前各补一次。幂等：已在那个类上的不算改动。与 [`apply`]
/// 同一条规矩：人定过类的不动（`type_source = 'human'`），`proposed_type` 一并清掉
pub async fn apply_bound<'e>(
    pool: impl Executor<'e, Database = MySql>,
    kb_id: Uuid,
) -> AppResult<u64> {
    // PG 的 `UPDATE … FROM` 在 OB 换成多表 UPDATE：先连后设，条件都在 WHERE 里
    let sql = format!(
        "UPDATE entities e
            JOIN type_bindings b ON b.kb_id = e.kb_id AND {kind} = b.kind_word
            SET e.type_id = b.type_id, e.type_source = 'aligned', e.proposed_type = NULL, e.updated_at = now(6)
          WHERE e.kb_id = ? AND b.status = 'bound' AND b.type_id IS NOT NULL
            AND e.merged_into IS NULL AND e.type_source <> 'human'
            AND e.specific_type IS NOT NULL
            AND NOT (e.type_id <=> b.type_id)",
        kind = kind_word_sql("e.specific_type")
    );
    let res = sqlx::query(&sql).bind(kb_id).execute(pool).await?;
    Ok(res.rows_affected())
}

/// 抽取时用的绑定表：归一过的类别词 → 类 id，只有绑上的。
pub async fn bound_map(pool: &MySqlPool, kb_id: Uuid) -> AppResult<HashMap<String, Uuid>> {
    let rows: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT kind_word, type_id FROM type_bindings
         WHERE kb_id = ? AND status = 'bound' AND type_id IS NOT NULL",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// 没有类对得上的类别词：把模型提的类名记在实体的 `proposed_type` 上，类型消解读它。
///
/// 只写第一次、最长 60 字；只提活着的、还没类的、人没
/// 定过的实体——采纳时人定过的不会被认领，数进「将重新归类 N 个」里就是虚的。
/// 返回写上的行数。
pub async fn propose(
    pool: &MySqlPool,
    kb_id: Uuid,
    kind_word: &str,
    spelling: &str,
) -> AppResult<u64> {
    let spelling = spelling.trim();
    if spelling.is_empty() {
        return Err(AppError::Validation(
            "a proposal needs the document's spelling".into(),
        ));
    }
    let sql = format!(
        "UPDATE entities SET proposed_type = left(?, 60)
          WHERE kb_id = ? AND merged_into IS NULL AND type_id IS NULL
            AND type_source <> 'human' AND proposed_type IS NULL
            AND specific_type IS NOT NULL AND {kind} = ?",
        kind = kind_word_sql("specific_type")
    );
    let res = sqlx::query(&sql)
        .bind(spelling)
        .bind(kb_id)
        .bind(normalize(kind_word))
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

#[cfg(test)]
#[path = "type_bindings_catch_up_tests.rs"]
mod catch_up_tests;

#[cfg(test)]
mod tests {
    use super::{normalize, ClassSnapshot};
    use chrono::{DateTime, Utc};
    use uuid::Uuid;

    #[test]
    fn a_kind_word_is_one_word_however_spaced_or_cased() {
        assert_eq!(
            normalize("  Stockholder   Proposal "),
            "stockholder proposal"
        );
        assert_eq!(normalize("Company"), "company");
        assert_eq!(normalize("指标"), "指标");
        assert_eq!(normalize("   "), "");
    }

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().expect("timestamp")
    }

    /// organization ⊂ legal_entity；agent 暂时没有父类
    fn snapshot() -> (ClassSnapshot, [Uuid; 3]) {
        let ids = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
        let [org, legal, _] = ids;
        let mut s = ClassSnapshot::default();
        for id in ids {
            s.versions.insert(id, at("2026-09-26T00:00:00Z"));
            s.parents.insert(id, Vec::new());
        }
        s.parents.insert(org, vec![legal]);
        (s, ids)
    }

    #[test]
    fn a_basis_names_what_was_shown_not_the_order_it_was_shown_in() {
        let (s, [org, legal, _]) = snapshot();
        assert_eq!(s.basis(&[org, legal]), s.basis(&[legal, org]));
        assert_eq!(s.basis(&[org, legal]), s.basis(&[org, legal, org]));
        assert_ne!(s.basis(&[org, legal]), s.basis(&[org]));
    }

    #[test]
    fn an_edit_a_grandparent_edge_or_a_deleted_candidate_changes_the_basis() {
        let (s, [org, legal, agent]) = snapshot();
        let before = s.basis(&[org]);

        let mut edited = s.clone();
        edited.versions.insert(org, at("2026-09-26T00:00:01Z"));
        assert_ne!(before, edited.basis(&[org]), "an edit moves updated_at");

        // 父边的增删不碰 updated_at：org 的祖父变了，org 的指纹也得变
        let mut rooted = s.clone();
        rooted.parents.insert(legal, vec![agent]);
        assert_ne!(
            before,
            rooted.basis(&[org]),
            "a grandparent is in the closure"
        );

        let mut gone = s.clone();
        gone.versions.remove(&org);
        gone.parents.remove(&org);
        assert_ne!(
            before,
            gone.basis(&[org]),
            "a deleted candidate is a change"
        );
    }

    #[test]
    fn a_diamond_or_a_cycle_still_gives_one_closure() {
        let (mut s, [org, legal, agent]) = snapshot();
        // 菱形：org → legal、org → agent，legal → agent
        s.parents.insert(org, vec![legal, agent]);
        s.parents.insert(legal, vec![agent]);
        assert_eq!(s.ancestors(org), {
            let mut v = vec![legal, agent];
            v.sort();
            v
        });
        // 编辑器不许环；万一有，走得完且不把自己算进祖先
        s.parents.insert(agent, vec![org]);
        assert!(!s.ancestors(org).contains(&org));
        let _ = s.basis(&[org, legal, agent]);
    }
}