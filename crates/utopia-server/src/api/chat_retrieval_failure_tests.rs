//! 两种检索失败要各说各的原因，底层诊断只能留在服务端。
use super::*;

#[tokio::test]
async fn mapping_and_document_retrieval_failures_have_distinct_safe_codes() -> anyhow::Result<()> {
    for (table, code, message) in [
        (
            "concept_mappings",
            "mapping_search_failed",
            "Could not retrieve relevant mappings.",
        ),
        ("chunks", "search_failed", "Could not search the documents."),
    ] {
        let Some(f) = fixture(Scripted::new(vec![Reply::Http(400), Reply::Http(400)])).await?
        else {
            return Ok(());
        };
        let mapping = table == "concept_mappings";
        let source = if mapping {
            let id = utopia_store::datasources::create(
                &f.pool,
                &format!("mapping failure {}", f.kb),
                "postgres",
                "postgres://unused",
                f.user.id,
            )
            .await?;
            utopia_store::datasources::mount(&f.pool, f.kb, id).await?;
            Some(id)
        } else {
            // 真正走向量检索，让分块查询失败，不能只验证手工构造的错误帧。
            sqlx::query(
                "UPDATE llm_settings SET embed_base_url=chat_base_url, embed_model='test-embed'
                 WHERE workspace_id=(SELECT workspace_id FROM knowledge_bases WHERE id=?)",
            )
            .bind(f.kb)
            .execute(&f.pool)
            .await?;
            // OB 不支持 CREATE TEMP TABLE（1235）；和 mapping 一样用独立池，
            // 流开始后关池让分块查询真实报错。
            None
        };
        let result = async {
            // 流还没开始拉：问题已经落库。流开始前把这条独立池关掉，让真实查询失败；
            // 主池 f.pool 不受影响，后面照常断言和清理。
            let stream_pool = utopia_store::test_db::options()
                .max_connections(1)
                .connect_with((*f.pool.connect_options()).clone())
                .await?;
            let mut state = f.state.clone();
            state.pool = stream_pool.clone();
            let sse = chat(
                State(state),
                AuthUser(f.user.clone()),
                Path(f.kb),
                Json(ChatReq {
                    conversation_id: None,
                    message: "What is the revenue?".into(),
                    retry_message_id: None,
                }),
            )
            .await
            .map_err(|e| anyhow::anyhow!("chat handler refused the request: {}", e.0))?;
            stream_pool.close().await;
            let body = axum::body::to_bytes(
                sse.into_response().into_body(),
                4 * 1024 * 1024,
            )
            .await?;
            let sse = String::from_utf8_lossy(&body).into_owned();
            assert_eq!(sse.matches("event: error").count(), 1, "{sse}");
            assert!(!sse.contains("event: done"), "{sse}");
            let error = sse
                .split("\n\n")
                .find(|frame| frame.starts_with("event: error"))
                .and_then(|frame| frame.lines().find_map(|line| line.strip_prefix("data: ")))
                .expect("an error frame carries data");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(error)?,
                json!({"code":code, "error":message})
            );
            assert!(!sse.contains("does not exist"), "{sse}");
            let id: Uuid = sqlx::query_scalar("SELECT id FROM conversations WHERE kb_id=?")
                .bind(f.kb)
                .fetch_one(&f.pool)
                .await?;
            let messages = utopia_store::conversations::messages(&f.pool, id).await?;
            assert_eq!(messages.len(), 1, "only the question is stored");
            assert_eq!(messages[0].role, "user");
            assert!(f.state.live.attach(id).await.is_none());
            assert_eq!(f.requests().len(), if mapping { 0 } else { 2 });
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Some(id) = source {
            utopia_store::datasources::delete(&f.pool, id).await?;
        }
        f.cleanup().await?;
        result?;
    }
    Ok(())
}