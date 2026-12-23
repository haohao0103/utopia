//! Snippets 同步层纯逻辑测试（解析 / 归一化 / 对账预览）。

use super::*;

fn state(key: &str, sha: &str, missing: bool) -> SourceDocumentState {
    SourceDocumentState {
        external_key: key.into(),
        sha256: sha.into(),
        missing_since: missing.then(|| chrono::Utc::now()),
        deleted_at: None,
    }
}

#[test]
fn csv_rows_map_to_the_unified_snippet_fields() {
    let csv = "\u{feff}term,definition,aliases,tags,formula,unit,owner\n\
               GMV,成交额总计,成交总额;营收,交易;核心,,元,张三\n";
    let inputs = normalize_inputs(parse_feed("csv", csv.as_bytes()).unwrap()).unwrap();
    assert_eq!(inputs.len(), 1);
    let s = &inputs[0];
    assert_eq!(s.key, "GMV");
    assert_eq!(s.title, "GMV");
    assert_eq!(s.kind, "csv_row");
    assert_eq!(s.definition.as_deref(), Some("成交额总计"));
    assert_eq!(s.aliases, vec!["成交总额", "营收"]);
    assert_eq!(s.tags, vec!["交易", "核心"]);
    assert_eq!(s.unit.as_deref(), Some("元"));
    assert_eq!(s.owner.as_deref(), Some("张三"));
    assert!(s.render().contains("成交额总计"));
    assert!(s.render().contains("别名: 成交总额, 营收"));
}

#[test]
fn json_feed_accepts_array_and_wrapped_object() {
    let json = r#"{"items":[
        {"key":"gmv","term":"GMV","kind":"metric","definition":"成交额",
         "aliases":["成交总额","营收"],"tags":"交易,核心","formula":"sum(amount)","unit":"元"}
    ]}"#;
    let inputs = normalize_inputs(parse_feed("json", json.as_bytes()).unwrap()).unwrap();
    assert_eq!(inputs.len(), 1);
    let s = &inputs[0];
    assert_eq!(s.key, "gmv");
    assert_eq!(s.kind, "metric");
    assert_eq!(s.aliases, vec!["成交总额", "营收"]);
    assert_eq!(s.tags, vec!["交易", "核心"]);
    assert_eq!(s.formula.as_deref(), Some("sum(amount)"));
    // 只有中文定义也保留，且元字段被渲染进正文
    assert!(s.render().contains("公式: sum(amount)"));
}

#[test]
fn markdown_glossary_uses_second_level_headings_when_a_document_title_exists() {
    let md = "# 业务术语表\n\n## 留存率\n\n次日仍活跃的用户占比\n\n### 备注\n\n按自然日统计\n\n## GMV\n\n成交额总计\n";
    let inputs = normalize_inputs(parse_feed("glossary_md", md.as_bytes()).unwrap()).unwrap();
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0].key, "留存率");
    assert!(inputs[0].definition.as_deref().unwrap().contains("按自然日统计"));
    assert_eq!(inputs[1].key, "GMV");
    assert_eq!(inputs[1].definition.as_deref(), Some("成交额总计"));
}

#[test]
fn markdown_glossary_supports_flat_level_one_entries() {
    let md = "# GMV\n\n成交额总计\n\n# 留存率\n\n次日活跃占比\n";
    let inputs = normalize_inputs(parse_feed("glossary_md", md.as_bytes()).unwrap()).unwrap();
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0].key, "GMV");
    assert_eq!(inputs[1].key, "留存率");
}

#[test]
fn feed_domain_key_is_read_from_csv_and_json_and_absent_in_markdown() {
    let csv = "term,definition,domain_key\nGMV,成交额总计,finance\n";
    let inputs = normalize_inputs(parse_feed("csv", csv.as_bytes()).unwrap()).unwrap();
    assert_eq!(inputs[0].domain_key.as_deref(), Some("finance"));

    let json = r#"[{"key":"gmv","term":"GMV","definition":"成交额","domain_key":" finance "}]"#;
    let inputs = normalize_inputs(parse_feed("json", json.as_bytes()).unwrap()).unwrap();
    assert_eq!(inputs[0].domain_key.as_deref(), Some("finance"));

    let md = "## GMV\n\n成交额总计\n";
    let inputs = normalize_inputs(parse_feed("glossary_md", md.as_bytes()).unwrap()).unwrap();
    assert_eq!(inputs[0].domain_key, None);
}

#[test]
fn duplicate_keys_are_rejected_before_any_write() {
    let csv = "term,definition\nGMV,一\nGMV,二\n";
    let err = normalize_inputs(parse_feed("csv", csv.as_bytes()).unwrap()).unwrap_err();
    assert!(err.to_string().contains("duplicate snippet key `GMV`"));
}

#[test]
fn preview_classifies_added_updated_unchanged_and_tombstoned() {
    let inputs = normalize_inputs(
        parse_feed(
            "json",
            r#"[{"key":"same","term":"Same","definition":"不变"},
                 {"key":"changed","term":"Changed","definition":"新内容"},
                 {"key":"new","term":"New","definition":"新条目"}]"#
                .as_bytes(),
        )
        .unwrap(),
    )
    .unwrap();
    let same = &inputs[0];
    let states = vec![
        state("same", &sha_hex(same.render().as_bytes()), false),
        state("changed", &"0".repeat(64), false),
        state("gone", &"1".repeat(64), false),
    ];
    let preview = compute_preview(&inputs, &states, 0.75);
    assert_eq!(preview.added, 1);
    assert_eq!(preview.updated, 1);
    assert_eq!(preview.unchanged, 1);
    assert_eq!(preview.tombstoned, 1);
    assert_eq!(preview.live, 3);
    assert!(!preview.would_refuse, "1/3 即将删除 <= 75%，不应拒绝");
}

#[test]
fn fail_safe_refuses_when_more_than_threshold_would_be_tombstoned() {
    let inputs = normalize_inputs(
        parse_feed(
            "json",
            r#"[{"key":"keep","term":"Keep","definition":"保留"}]"#.as_bytes(),
        )
        .unwrap(),
    )
    .unwrap();
    let keep_sha = sha_hex(inputs[0].render().as_bytes());
    let states = vec![
        state("keep", &keep_sha, false),
        state("a", &"0".repeat(64), false),
        state("b", &"1".repeat(64), false),
        state("c", &"2".repeat(64), false),
        state("d", &"3".repeat(64), false),
    ];
    // 4 / 5 = 80% > 75%
    let preview = compute_preview(&inputs, &states, 0.75);
    assert_eq!(preview.tombstoned, 4);
    assert_eq!(preview.live, 5);
    assert!(preview.would_refuse);
    // 阈值可配置
    assert!(!compute_preview(&inputs, &states, 0.85).would_refuse);
}

#[test]
fn tombstoned_documents_are_not_counted_as_live_or_re_refused() {
    let inputs = normalize_inputs(
        parse_feed(
            "json",
            r#"[{"key":"a","term":"A","definition":"甲"}]"#.as_bytes(),
        )
        .unwrap(),
    )
    .unwrap();
    let states = vec![
        state("a", &sha_hex(inputs[0].render().as_bytes()), false),
        state("old", &"0".repeat(64), true),
    ];
    let preview = compute_preview(&inputs, &states, 0.0);
    assert_eq!(preview.live, 1);
    assert_eq!(preview.tombstoned, 0);
    assert!(!preview.would_refuse);
}

#[test]
fn config_requires_url_and_supported_format_and_validates_threshold() {
    let ok = SnippetsConfig::parse(&serde_json::json!({
        "url": "https://example.test/glossary.csv"
    }))
    .unwrap();
    assert_eq!(ok.format, "csv");
    assert_eq!(ok.delete_ratio_threshold, 0.75);

    assert!(SnippetsConfig::parse(&serde_json::json!({"format": "csv"})).is_err());
    assert!(SnippetsConfig::parse(&serde_json::json!({
        "url": "https://example.test/feed", "format": "xml"
    }))
    .is_err());
    assert!(SnippetsConfig::parse(&serde_json::json!({
        "url": "https://example.test/feed", "format": "csv", "delete_ratio_threshold": 1.5
    }))
    .is_err());
}