//! 场景包（0073）：按业务场景预置的一小套词汇，连同它要回答的问题。
//!
//! 标准本体包（`ontology_packs`，0008）给的是通用类型，不给语料要的谓词；场景包反过来：
//! 几个类、十来条属性和关系，定义是写给对齐器读的，单位和 datatype 已经选对，再加上这类
//! 语料要回答的能力问题（0061）。文件内嵌进二进制，离线部署也有。
//!
//! **走编辑器的路，不走 OWL 导入。** 类和属性用本体页同样的调用建出来，没有 IRI，是这个库
//! 自己的元素（0012）：能改、能删、导出时是库自己的词汇。问题按人提的记（`origin = person`，
//! 建库的人是作者）：勾上场景包就是这个人对库的要求。只在建库时装：新库没有事实，不必对账。
//! 规则（0073 修订 2026-12-01）同样走编辑器的路（`business_rules::create`）：条件指向的
//! 谓词此时已建好，签名的问题不存在了；新库没有事实，装了也不推，第一次物化才见结论。
//!
//! 键撞上已有元素（先装的标准包、另一个场景包）的跳过并报告，不合并不覆盖；定义域、值域
//! 只认包自己的类键或库里已有的键，认不出的丢掉那条声明、照样装。

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde::Deserialize;
use utopia_core::models::RelationAxioms;
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

use crate::state::AppState;

/// 一段双语文字：标签是数据，按库的 `ontology_lang` 取（0004）
#[derive(Debug, Clone, Deserialize)]
pub struct Text {
    pub zh: String,
    pub en: String,
}

impl Text {
    pub fn get(&self, lang: &str) -> &str {
        if lang == "zh" {
            &self.zh
        } else {
            &self.en
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Class {
    pub key: String,
    pub label: Text,
    pub description: Text,
    /// 父类的键，必须在本包里排在前面或已在库里
    #[serde(default)]
    pub parents: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Attribute {
    pub key: String,
    /// 挂在哪个类上（定义域）
    pub host: String,
    pub label: Text,
    pub description: Text,
    /// text / number / date / bool
    pub datatype: String,
    /// 数的单位，按这个语料写的那种；读不出的值记成 `attr_datatype` 丢弃
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default = "yes")]
    pub functional: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Relation {
    pub key: String,
    pub label: Text,
    pub description: Text,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub ranges: Vec<String>,
    /// state / event / eternal（0031）
    #[serde(default = "state")]
    pub temporal: String,
    #[serde(default)]
    pub functional: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Question {
    pub question: Text,
    #[serde(default)]
    pub expected_answer: Option<Text>,
    /// 答案要经过的类和属性（0061 决定 1 的「形状」），照原样存
    #[serde(default)]
    pub needs: Option<serde_json::Value>,
}

/// 一条预置的业务规则（0073 修订）。谓词与类**按键引用**，装的时候换成库里
/// 刚建好的 id——所以规则只能引用本包或先装的包里已有的键。操作数照原样存：
/// 集合比较是逐字的（0021），值要按库的语言写。
#[derive(Debug, Clone, Deserialize)]
pub struct Rule {
    pub name: Text,
    pub description: Text,
    /// 主类的键
    pub subject: String,
    /// typing | attribute | relation
    pub conclusion: String,
    /// typing 结论：归到哪个类
    #[serde(default)]
    pub conclude_class: Option<String>,
    /// attribute 结论：落在哪个属性上
    #[serde(default)]
    pub conclude_attribute: Option<String>,
    /// attribute 结论：写什么值，照原样存
    #[serde(default)]
    pub conclude_value: Option<serde_json::Value>,
    /// relation 结论：推出哪条关系
    #[serde(default)]
    pub conclude_relation: Option<String>,
    /// relation 结论：把 X 连到 Y 的那条边（0047）
    #[serde(default)]
    pub join: Option<String>,
    pub conditions: Vec<RuleCondition>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RuleCondition {
    /// 属性谓词的键
    pub attribute: String,
    pub op: String,
    #[serde(default)]
    pub operand: Option<serde_json::Value>,
    /// 读连接的哪一侧：x（主语）或 y（连接边另一头），缺省 x
    #[serde(default = "side_x")]
    pub side: String,
    #[serde(default)]
    pub group: i32,
}

fn side_x() -> String {
    "x".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScenarioPack {
    pub id: String,
    pub name: Text,
    pub summary: Text,
    #[serde(default)]
    pub classes: Vec<Class>,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
    #[serde(default)]
    pub relations: Vec<Relation>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub questions: Vec<Question>,
}

fn yes() -> bool {
    true
}
fn state() -> String {
    "state".into()
}

const FILES: &[(&str, &str)] = &[
    (
        "enterprise-profile",
        include_str!("../packs/scenarios/enterprise-profile.json"),
    ),
    (
        "contract-chain",
        include_str!("../packs/scenarios/contract-chain.json"),
    ),
    (
        "personnel-records",
        include_str!("../packs/scenarios/personnel-records.json"),
    ),
    (
        "profile-assets",
        include_str!("../packs/scenarios/profile-assets.json"),
    ),
    (
        "profile-correction",
        include_str!("../packs/scenarios/profile-correction.json"),
    ),
];

/// 内嵌的全部场景包。文件写错是构建的问题，不是运行时的：这里直接 panic，测试
/// [`tests::every_shipped_pack_parses_and_resolves`] 在 CI 里先于任何部署撞上它
pub static PACKS: LazyLock<Vec<ScenarioPack>> = LazyLock::new(|| {
    FILES
        .iter()
        .map(|(id, text)| {
            let pack: ScenarioPack = serde_json::from_str(text)
                .unwrap_or_else(|e| panic!("scenario pack {id} does not parse: {e}"));
            assert_eq!(&pack.id, id, "scenario pack file {id} carries another id");
            pack
        })
        .collect()
});

pub fn get(id: &str) -> Option<&'static ScenarioPack> {
    PACKS.iter().find(|p| p.id == id)
}

/// 装了什么、跳过了什么。`skipped` 是人读的句子：键撞上了谁、哪条声明认不出
#[derive(Debug, Default, serde::Serialize)]
pub struct Report {
    pub classes: usize,
    pub properties: usize,
    pub rules: usize,
    pub questions: usize,
    pub skipped: Vec<String>,
}

/// 把几个场景包装进一个新库。`lang` 是库的 `ontology_lang`：标签与定义按它取。
/// 建了东西就排一份 `embed_ontology`，第一次对齐之前元素得有向量（同编辑器与导入）
pub async fn install(
    state: &AppState,
    kb_id: Uuid,
    actor: Uuid,
    lang: &str,
    ids: &[String],
) -> AppResult<Report> {
    let mut report = Report::default();
    if ids.is_empty() {
        return Ok(report);
    }
    let packs: Vec<&ScenarioPack> = ids
        .iter()
        .map(|id| {
            get(id).ok_or_else(|| AppError::invalid("unknown_pack", format!("未知的场景包：{id}")))
        })
        .collect::<AppResult<_>>()?;
    let pool = &state.pool;
    // 库里已有的键（先装的标准包、前一个场景包）：撞上的跳过，声明可以指向它们
    let mut classes: HashMap<String, Uuid> =
        sqlx::query_as::<_, (String, Uuid)>("SELECT `key`, id FROM entity_types WHERE kb_id = ?")
            .bind(kb_id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let mut properties: HashMap<String, Uuid> =
        sqlx::query_as::<_, (String, Uuid)>("SELECT `key`, id FROM relation_types WHERE kb_id = ?")
            .bind(kb_id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let mut new_elements: Vec<(String, String)> = Vec::new();
    for pack in &packs {
        for c in &pack.classes {
            if classes.contains_key(&c.key) {
                report
                    .skipped
                    .push(format!("{}: class {} already exists", pack.id, c.key));
                continue;
            }
            let mut parents = Vec::new();
            for p in &c.parents {
                match classes.get(p) {
                    Some(id) => parents.push(*id),
                    None => report
                        .skipped
                        .push(format!("{}: parent {p} of {} not found", pack.id, c.key)),
                }
            }
            let id = utopia_store::ontology::create_entity_type(
                pool,
                kb_id,
                &c.key,
                c.label.get(lang),
                "#64748b",
                "circle",
                &parents,
                c.description.get(lang),
            )
            .await?;
            classes.insert(c.key.clone(), id);
            new_elements.push(("entity_type".to_string(), c.key.clone()));
            report.classes += 1;
        }
        for a in &pack.attributes {
            if properties.contains_key(&a.key) {
                report
                    .skipped
                    .push(format!("{}: property {} already exists", pack.id, a.key));
                continue;
            }
            let Some(host) = classes.get(&a.host) else {
                report.skipped.push(format!(
                    "{}: host {} of {} not found",
                    pack.id, a.host, a.key
                ));
                continue;
            };
            let id = utopia_store::ontology::create_relation_type(
                pool,
                kb_id,
                &a.key,
                a.label.get(lang),
                "state",
                RelationAxioms {
                    functional: a.functional,
                    ..RelationAxioms::default()
                },
                a.description.get(lang),
                "attribute",
                &[*host],
                &[],
                Some(a.datatype.as_str()),
                a.unit.as_deref(),
            )
            .await?;
            properties.insert(a.key.clone(), id);
            new_elements.push(("attribute_type".to_string(), a.key.clone()));
            report.properties += 1;
        }
        for r in &pack.relations {
            if properties.contains_key(&r.key) {
                report
                    .skipped
                    .push(format!("{}: property {} already exists", pack.id, r.key));
                continue;
            }
            let mut resolve = |keys: &[String], side: &str| -> Vec<Uuid> {
                keys.iter()
                    .filter_map(|k| {
                        let id = classes.get(k).copied();
                        if id.is_none() {
                            report
                                .skipped
                                .push(format!("{}: {side} {k} of {} not found", pack.id, r.key));
                        }
                        id
                    })
                    .collect()
            };
            let domains = resolve(&r.domains, "domain");
            let ranges = resolve(&r.ranges, "range");
            let id = utopia_store::ontology::create_relation_type(
                pool,
                kb_id,
                &r.key,
                r.label.get(lang),
                &r.temporal,
                RelationAxioms {
                    functional: r.functional,
                    ..RelationAxioms::default()
                },
                r.description.get(lang),
                "relation",
                &domains,
                &ranges,
                None,
                None,
            )
            .await?;
            properties.insert(r.key.clone(), id);
            new_elements.push(("relation_type".to_string(), r.key.clone()));
            report.properties += 1;
        }
        // 规则排在类与属性之后：条件与结论指向的键此时都已建好。同名的跳过，
        // 与类/属性同一条规矩；认不出的键丢掉那条规则并报告，不装半截的
        let existing_rules: HashSet<String> = sqlx::query_as::<_, (String,)>(
            "SELECT name FROM attribute_rules WHERE kb_id = ?",
        )
        .bind(kb_id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|(n,)| n)
        .collect();
        let mut installed_rules = existing_rules;
        for rule in &pack.rules {
            let name = rule.name.get(lang);
            if installed_rules.contains(name) {
                report
                    .skipped
                    .push(format!("{}: rule {name} already exists", pack.id));
                continue;
            }
            // 集合比较逐字（0021）：操作数与结论值里的字符串按库的语言取。
            // 包里写成 {"zh": […], "en": […]} / {"zh": "…", "en": "…"}
            let pick = |v: &serde_json::Value| -> serde_json::Value {
                match v.get(lang) {
                    Some(t) => t.clone(),
                    None => v.clone(),
                }
            };
            let Some(subject) = classes.get(&rule.subject).copied() else {
                report.skipped.push(format!(
                    "{}: subject {} of rule {name} not found",
                    pack.id, rule.subject
                ));
                continue;
            };
            let mut missing: Option<String> = None;
            let resolve = |key: &str, properties: &HashMap<String, Uuid>| -> Option<Uuid> {
                properties.get(key).copied()
            };
            let conditions: Vec<utopia_store::business_rules::ConditionInput> = rule
                .conditions
                .iter()
                .filter_map(|c| match resolve(&c.attribute, &properties) {
                    Some(pid) => Some(utopia_store::business_rules::ConditionInput {
                        group: c.group,
                        predicate_id: pid,
                        op: c.op.clone(),
                        operand: c.operand.as_ref().map(&pick),
                        side: c.side.clone(),
                    }),
                    None => {
                        missing.get_or_insert_with(|| c.attribute.clone());
                        None
                    }
                })
                .collect();
            let conclude_class = rule.conclude_class.as_deref().and_then(|k| {
                let id = classes.get(k).copied();
                if id.is_none() {
                    missing.get_or_insert_with(|| k.to_string());
                }
                id
            });
            let conclude_predicate = match rule.conclusion.as_str() {
                "attribute" => rule.conclude_attribute.as_deref().and_then(|k| {
                    let id = resolve(k, &properties);
                    if id.is_none() {
                        missing.get_or_insert_with(|| k.to_string());
                    }
                    id
                }),
                "relation" => rule.conclude_relation.as_deref().and_then(|k| {
                    let id = resolve(k, &properties);
                    if id.is_none() {
                        missing.get_or_insert_with(|| k.to_string());
                    }
                    id
                }),
                _ => None,
            };
            let join = rule.join.as_deref().and_then(|k| {
                let id = resolve(k, &properties);
                if id.is_none() {
                    missing.get_or_insert_with(|| k.to_string());
                }
                id
            });
            if let Some(key) = missing {
                report.skipped.push(format!(
                    "{}: property {key} of rule {name} not found",
                    pack.id
                ));
                continue;
            }
            let id = utopia_store::business_rules::create(
                pool,
                kb_id,
                name,
                rule.description.get(lang),
                subject,
                &rule.conclusion,
                conclude_class,
                conclude_predicate,
                rule.conclude_value.as_ref().map(&pick),
                None,
                join,
                &conditions,
            )
            .await?;
            let _ = utopia_store::audit::record(
                pool,
                Some(kb_id),
                actor,
                "rule.created",
                "attribute_rule",
                Some(id),
                serde_json::json!({ "name": name, "pack": pack.id }),
            )
            .await;
            installed_rules.insert(name.to_string());
            report.rules += 1;
        }
        for q in &pack.questions {
            let text = q.question.get(lang);
            if utopia_store::competency_questions::exists_text(pool, kb_id, text).await? {
                report
                    .skipped
                    .push(format!("{}: question already exists: {text}", pack.id));
                continue;
            }
            utopia_store::competency_questions::create(
                pool,
                kb_id,
                utopia_store::competency_questions::NewQuestion {
                    question: text,
                    expected_answer: q.expected_answer.as_ref().map(|t| t.get(lang)),
                    needs: q.needs.as_ref(),
                    origin: "person",
                    status: "accepted",
                    created_by: Some(actor),
                },
            )
            .await?;
            report.questions += 1;
        }
        let _ = utopia_store::audit::record(
            pool,
            Some(kb_id),
            actor,
            "scenario_pack.installed",
            "knowledge_base",
            Some(kb_id),
            serde_json::json!({ "pack": pack.id, "lang": lang }),
        )
        .await;
    }
    if report.classes + report.properties > 0 {
        // 新元素要有向量，对齐的短名单才看得见它（同 `reindex_then_align`）
        utopia_store::jobs::enqueue_unless_queued_after(
            pool,
            "embed_ontology",
            serde_json::json!({ "kb_id": kb_id }),
            std::time::Duration::from_secs(2),
        )
        .await?;
    }
    // 装完按规则把新元素归入未归档域（0077 §5.2）；失败只告警，不推翻这次安装
    if let Err(e) = utopia_store::domains::assign_elements(pool, kb_id, &new_elements).await {
        tracing::warn!(%kb_id, error = %e, "场景包装入后自动归入业务域失败");
    }
    if !report.skipped.is_empty() {
        tracing::info!(%kb_id, skipped = ?report.skipped, "场景包有跳过的元素");
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::{Text, PACKS};
    use std::collections::HashSet;

    /// 文件是手写的 JSON：解析得了、键不重复、每条声明都指向本包排在前面的类、datatype 合法
    #[test]
    fn every_shipped_pack_parses_and_resolves() {
        assert_eq!(PACKS.len(), 5);
        for pack in PACKS.iter() {
            let mut classes: HashSet<&str> = HashSet::new();
            for c in &pack.classes {
                for p in &c.parents {
                    assert!(
                        classes.contains(p.as_str()),
                        "{}: parent {p} of {} comes later",
                        pack.id,
                        c.key
                    );
                }
                assert!(classes.insert(&c.key), "{}: class {} twice", pack.id, c.key);
            }
            let mut properties: HashSet<&str> = HashSet::new();
            for a in &pack.attributes {
                assert!(
                    classes.contains(a.host.as_str()),
                    "{}: host {} of {}",
                    pack.id,
                    a.host,
                    a.key
                );
                assert!(
                    matches!(a.datatype.as_str(), "text" | "number" | "date" | "bool"),
                    "{}: {}",
                    pack.id,
                    a.key
                );
                assert!(
                    properties.insert(&a.key),
                    "{}: property {} twice",
                    pack.id,
                    a.key
                );
            }
            for r in &pack.relations {
                for k in r.domains.iter().chain(r.ranges.iter()) {
                    assert!(
                        classes.contains(k.as_str()),
                        "{}: {k} of {}",
                        pack.id,
                        r.key
                    );
                }
                assert!(
                    matches!(r.temporal.as_str(), "state" | "event" | "eternal"),
                    "{}: {}",
                    pack.id,
                    r.key
                );
                assert!(
                    properties.insert(&r.key),
                    "{}: property {} twice",
                    pack.id,
                    r.key
                );
            }
            // 规则引用的键都得在：主类是类，条件/结论/连接是属性或关系；
            // 结论的形状与连接只在 relation 时成对（同 business_rules 的校验）
            for rule in &pack.rules {
                assert!(
                    classes.contains(rule.subject.as_str()),
                    "{}: subject {} of rule {}",
                    pack.id,
                    rule.subject,
                    rule.name.en
                );
                assert!(
                    !rule.conditions.is_empty(),
                    "{}: rule {} without conditions",
                    pack.id,
                    rule.name.en
                );
                for c in &rule.conditions {
                    assert!(
                        properties.contains(c.attribute.as_str()),
                        "{}: condition {} of rule {}",
                        pack.id,
                        c.attribute,
                        rule.name.en
                    );
                    assert!(
                        matches!(c.side.as_str(), "x" | "y"),
                        "{}: side {} of rule {}",
                        pack.id,
                        c.side,
                        rule.name.en
                    );
                }
                match rule.conclusion.as_str() {
                    "typing" => {
                        let k = rule.conclude_class.as_deref().unwrap_or("");
                        assert!(
                            classes.contains(k),
                            "{}: class {k} of rule {}",
                            pack.id,
                            rule.name.en
                        );
                        assert!(
                            rule.conclude_value.is_none() && rule.join.is_none(),
                            "{}: typing rule {} takes no value or join",
                            pack.id,
                            rule.name.en
                        );
                    }
                    "attribute" => {
                        let k = rule.conclude_attribute.as_deref().unwrap_or("");
                        assert!(
                            properties.contains(k),
                            "{}: conclusion {k} of rule {}",
                            pack.id,
                            rule.name.en
                        );
                        assert!(
                            rule.conclude_value.is_some() && rule.join.is_none(),
                            "{}: attribute rule {} needs a value and no join",
                            pack.id,
                            rule.name.en
                        );
                    }
                    "relation" => {
                        let k = rule.conclude_relation.as_deref().unwrap_or("");
                        let j = rule.join.as_deref().unwrap_or("");
                        assert!(
                            properties.contains(k) && properties.contains(j),
                            "{}: relation rule {} needs its predicates",
                            pack.id,
                            rule.name.en
                        );
                    }
                    other => panic!("{}: conclusion {other} of rule {}", pack.id, rule.name.en),
                }
            }
            assert!(
                !pack.questions.is_empty(),
                "{}: a pack ships with its questions",
                pack.id
            );
            for t in pack
                .classes
                .iter()
                .map(|c| &c.description)
                .chain(pack.attributes.iter().map(|a| &a.description))
                .chain(pack.relations.iter().map(|r| &r.description))
            {
                assert!(
                    !t.zh.trim().is_empty() && !t.en.trim().is_empty(),
                    "{}: a definition in both languages",
                    pack.id
                );
            }
        }
    }

    #[test]
    fn a_label_follows_the_base_language() {
        let t = Text {
            zh: "企业".into(),
            en: "Company".into(),
        };
        assert_eq!(t.get("zh"), "企业");
        assert_eq!(t.get("en"), "Company");
        assert_eq!(t.get("fr"), "Company");
    }
}