use async_trait::async_trait;
use laravel::http::client;
use workos::transport::{HttpRequest, HttpResponse, HttpTransport, TransportError};

/// Sends the SDK's requests through the framework's HTTP client, so they share its connection
/// pool, log as its requests do (with credentials stripped), carry its tracing spans, and answer
/// to `client::fake()` in an application's tests.
pub(crate) struct Transport;

#[async_trait]
impl HttpTransport for Transport {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let content_type = request
            .headers
            .get(laravel::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/json")
            .to_owned();
        let headers = request
            .headers
            .iter()
            .filter(|(name, _)| **name != laravel::http::header::CONTENT_TYPE)
            .filter_map(|(name, value)| {
                Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
            });
        let mut pending = client::request(request.method, request.url).headers(headers);
        if let Some(body) = request.body {
            pending = pending.body(body, content_type);
        }
        let response = pending.send().await.map_err(|error| match error {
            client::Error::Connection(connection) if connection.is_timeout() => {
                TransportError::timeout(connection)
            }
            client::Error::Connection(connection) => TransportError::connect(connection),
            other => TransportError::other(other.to_string()),
        })?;
        Ok(HttpResponse {
            status: response.status(),
            headers: response.headers().clone(),
            body: response.bytes().clone(),
        })
    }
}
