//! Optional local encoder. Recall may encode a query; it never invokes a
//! completion or sends evidence to an extractor. Different models never mix.
use crate::Unavailable;
use serde::Deserialize;
use std::time::Duration;

#[derive(Clone)]
pub struct Encoder {
    url: String,
    pub(crate) model: String,
    client: reqwest::Client,
}

#[derive(Deserialize)]
struct Vector {
    index: usize,
    embedding: Vec<f32>,
}
#[derive(Deserialize)]
struct Batch {
    data: Vec<Vector>,
}

impl Encoder {
    pub fn new(url: &str, model: &str) -> Result<Self, Unavailable> {
        let target = reqwest::Url::parse(url).map_err(|_| Unavailable)?;
        if target.scheme() != "http"
            || !matches!(target.host_str(), Some("127.0.0.1" | "[::1]"))
            || !target.username().is_empty()
            || target.password().is_some()
            || target.query().is_some()
            || target.fragment().is_some()
            || !target.path().ends_with("/embeddings")
            || model.contains(char::is_control)
            || model.trim().is_empty()
            || model.len() > 256
        {
            return Err(Unavailable);
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(1500))
            .build()
            .map_err(|_| Unavailable)?;
        Ok(Self {
            client,
            model: model.into(),
            url: target.to_string(),
        })
    }

    pub(crate) async fn encode(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, Unavailable> {
        if texts.is_empty() {
            return Ok(vec![]);
        }
        let mut reply = self
            .client
            .post(&self.url)
            .json(&serde_json::json!({"model":self.model,"input":texts,"encoding_format":"float"}))
            .send()
            .await
            .map_err(|_| Unavailable)?
            .error_for_status()
            .map_err(|_| Unavailable)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(|_| Unavailable)? {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                return Err(Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        let mut batch: Batch = serde_json::from_slice(&bytes).map_err(|_| Unavailable)?;
        batch.data.sort_by_key(|v| v.index);
        let width = batch.data.first().ok_or(Unavailable)?.embedding.len();
        if batch.data.len() != texts.len()
            || !(1..=4096).contains(&width)
            || batch.data.iter().enumerate().any(|(i, v)| {
                v.index != i
                    || v.embedding.len() != width
                    || !v.embedding.iter().all(|n| n.is_finite() && n.abs() < 1e6)
                    || v.embedding.iter().all(|x| *x == 0.0)
            })
        {
            return Err(Unavailable);
        }
        Ok(batch.data.into_iter().map(|r| r.embedding).collect())
    }
}
