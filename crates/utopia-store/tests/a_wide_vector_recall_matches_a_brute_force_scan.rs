//! 真实维度的向量 recall 对拍（3072 / 4096）。
//!
//! 库里现在的列都是 `VECTOR(1024)`，但换模型是迟早的事：text-embedding-3-large 是
//! 3072，再往上到 4096。OB 的 HNSW 索引维度上限实测就是 4096（`VECTOR(8192)` 报
//! 1235 `vec index dim larger than 4096 is not supported`，列本身能到 16000），
//! 超过就只剩全表精确扫描。所以维度这件事得先对拍清楚，不能等换了模型才发现
//! 「索引建不出来」或者「近邻查回来的是错的」。
//!
//! 对拍两件事：
//! - OB 的 `cosine_distance` 算出来的值，和应用层按定义算的（1 - cos）一致
//! - OB 走索引回的那几条，和应用层暴力排序的 Top-K 是同一批（recall）

use utopia_core::Vector;

const ROWS: i32 = 200;
const TOP_K: usize = 10;

/// 确定性伪随机单位向量：不引 rand，测试可复现
fn unit_vector(seed: u64, dims: usize) -> Vec<f32> {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut v = Vec::with_capacity(dims);
    for _ in 0..dims {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let x = ((state >> 33) as f32) / ((1u32 << 31) as f32);
        v.push(x * 2.0 - 1.0);
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.into_iter().map(|x| x / norm).collect()
}

/// 余弦距离按定义算：1 - cos(a, b)
fn cosine_distance(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum();
    let na: f64 = a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    let nb: f64 = b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    1.0 - dot / (na * nb)
}

#[tokio::test]
async fn a_wide_vector_recall_matches_a_brute_force_scan() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    for dims in [3072usize, 4096] {
        let table = format!("wide_vec_probe_{dims}");
        sqlx::query(&format!("DROP TABLE IF EXISTS `{table}`"))
            .execute(&pool)
            .await?;
        sqlx::query(&format!(
            "CREATE TABLE `{table}` (id INT PRIMARY KEY, embedding VECTOR({dims}) NOT NULL) \
             ENGINE=InnoDB"
        ))
        .execute(&pool)
        .await?;
        for id in 0..ROWS {
            let v = unit_vector(id as u64 + 1, dims);
            sqlx::query(&format!("INSERT INTO `{table}` (id, embedding) VALUES (?, ?)"))
                .bind(id)
                .bind(Vector::from(v).to_literal())
                .execute(&pool)
                .await?;
        }
        // 真实维度下索引建得出来——这是这个用例的第一条断言
        sqlx::query(&format!(
            "CREATE VECTOR INDEX {table}_idx ON `{table}` (embedding) \
             WITH (distance=cosine, type=hnsw)"
        ))
        .execute(&pool)
        .await?;

        let query = unit_vector(9_999, dims);
        let literal = Vector::from(query.clone()).to_literal();
        // 照读路径的三条规矩：维度写字面量、距离写函数、外层补一次真排序
        let rows: Vec<(i32, f64)> = sqlx::query_as(&format!(
            "SELECT id, distance FROM ( \
                 SELECT id, CAST(cosine_distance(embedding, ?) AS DOUBLE) AS distance \
                   FROM `{table}` WHERE vector_dims(embedding) = {dims} \
                   ORDER BY cosine_distance(embedding, ?) LIMIT {TOP_K} \
             ) AS near ORDER BY distance + 0, id"
        ))
        .bind(literal.as_str())
        .bind(literal.as_str())
        .fetch_all(&pool)
        .await?;

        // 应用层暴力：全表读回来，按定义算距离排序
        let all: Vec<(i32, Vec<u8>)> =
            sqlx::query_as(&format!("SELECT id, embedding FROM `{table}`"))
                .fetch_all(&pool)
                .await?;
        let mut brute: Vec<(i32, f64)> = all
            .iter()
            .map(|(id, raw)| {
                let v = Vector::parse(raw).expect("向量列读回来是 JSON 数组文本");
                (*id, cosine_distance(&query, v.as_slice()))
            })
            .collect();
        brute.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let expected: Vec<i32> = brute.iter().take(TOP_K).map(|(id, _)| *id).collect();

        sqlx::query(&format!("DROP TABLE `{table}`"))
            .execute(&pool)
            .await?;

        assert_eq!(rows.len(), TOP_K, "{dims} 维：回满 {TOP_K} 条");
        for (id, distance) in &rows {
            let brute_distance = brute
                .iter()
                .find(|(other, _)| other == id)
                .map(|(_, d)| *d)
                .expect("回来的 id 都在表里");
            assert!(
                (distance - brute_distance).abs() < 1e-3,
                "{dims} 维：id {id} 的距离 OB 算 {distance}，按定义算 {brute_distance}"
            );
        }
        let hit = rows
            .iter()
            .filter(|(id, _)| expected.contains(id))
            .count() as f64
            / TOP_K as f64;
        assert!(
            hit >= 0.9,
            "{dims} 维：recall {hit}，OB 回 {:?}，暴力排 {:?}",
            rows.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            expected
        );
    }
    Ok(())
}