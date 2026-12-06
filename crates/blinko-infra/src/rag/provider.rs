use async_trait::async_trait;
use blinko_core::{
    domain::embedding::{EmbeddingError, EmbeddingRequest, EmbeddingResult},
    ports::embedding::EmbeddingProvider,
};
use reqwest::{
    Client, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue},
};
use serde::Deserialize;
use std::time::Duration;
use url::Url;
/// Credentials only live in sensitive HTTP headers; raw responses never reach errors.
pub struct OpenAiEmbeddingProvider {
    client: Client,
    endpoint: Url,
    timeout: Duration,
}
impl OpenAiEmbeddingProvider {
    pub fn new(base: &str, key: &str, timeout: Duration) -> EmbeddingResult<Self> {
        let mut endpoint = Url::parse(base).map_err(|_| EmbeddingError::InvalidInput)?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || timeout.is_zero()
            || timeout > Duration::from_secs(3600)
        {
            return Err(EmbeddingError::InvalidInput);
        }
        endpoint
            .path_segments_mut()
            .map_err(|_| EmbeddingError::InvalidInput)?
            .pop_if_empty()
            .push("embeddings");
        let mut headers = HeaderMap::new();
        if !key.is_empty() {
            let mut value = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| EmbeddingError::InvalidInput)?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        let mut builder = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout);
        if endpoint.host_str().is_some_and(|h| {
            h == "localhost"
                || h.parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }) {
            builder = builder.no_proxy();
        }
        Ok(Self {
            client: builder.build().map_err(|_| EmbeddingError::InvalidInput)?,
            endpoint,
            timeout,
        })
    }
}
#[derive(Deserialize)]
struct WireResponse {
    data: Vec<WireVector>,
    model: Option<String>,
}
#[derive(Deserialize)]
struct WireVector {
    index: usize,
    embedding: Vec<f32>,
}
#[async_trait]
impl EmbeddingProvider for OpenAiEmbeddingProvider {
    async fn embed(&self, request: EmbeddingRequest) -> EmbeddingResult<Vec<Vec<f32>>> {
        request.validate()?;
        tokio::time::timeout(self.timeout,async {
            let mut response=self.client.post(self.endpoint.clone()).header(CONTENT_TYPE,"application/json").body(serde_json::to_vec(&serde_json::json!({"model":request.model,"input":request.texts,"dimensions":request.dimensions,"encoding_format":"float"})).map_err(|_|EmbeddingError::InvalidInput)?).send().await.map_err(|e|if e.is_timeout(){EmbeddingError::Timeout}else{EmbeddingError::Transport})?;
            if response.status()==StatusCode::TOO_MANY_REQUESTS{return Err(EmbeddingError::RateLimited);}
            if !response.status().is_success(){return Err(EmbeddingError::ProviderUnavailable);}
            let mut bytes=Vec::new();
            while let Some(part)=response.chunk().await.map_err(|e|if e.is_timeout(){EmbeddingError::Timeout}else{EmbeddingError::Transport})? {if bytes.len()+part.len()>4*1024*1024{return Err(EmbeddingError::InvalidResponse);}bytes.extend_from_slice(&part);}
            let mut wire:WireResponse=serde_json::from_slice(&bytes).map_err(|_|EmbeddingError::InvalidResponse)?;
            if wire.model.as_ref().is_some_and(|m|m!=&request.model) || wire.data.len()!=request.texts.len(){return Err(EmbeddingError::InvalidResponse);}
            wire.data.sort_by_key(|v|v.index);
            if wire.data.iter().enumerate().any(|(i,v)|i!=v.index){return Err(EmbeddingError::InvalidResponse);}
            let values:Vec<_>=wire.data.into_iter().map(|v|v.embedding).collect();
            blinko_core::domain::embedding::validate_vectors(&values,request.texts.len(),request.dimensions)?;Ok(values)
        }).await.map_err(|_|EmbeddingError::Timeout)?
    }
}
