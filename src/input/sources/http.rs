use crate::input::{
    AsyncAdapterStream, AsyncMediaSource, AudioStream, AudioStreamError, Compose, Input,
};
use async_trait::async_trait;
use futures::TryStreamExt;
use parking_lot::Mutex;
use pin_project::pin_project;
use reqwest::{
    header::{
        HeaderMap, HeaderName, HeaderValue, ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, RANGE,
        RETRY_AFTER,
    },
    Client, StatusCode,
};
use std::{
    future::Future,
    io::{Error as IoError, ErrorKind as IoErrorKind, Result as IoResult, SeekFrom},
    pin::Pin,
    task::{ready, Context, Poll},
    time::Duration,
};
use symphonia_core::io::MediaSource;
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tokio_util::io::StreamReader;

/// Shared HTTP client wrapper for [`HttpRequest`].
#[derive(Clone, Debug, Default)]
pub struct HttpClient(Client);

impl HttpClient {
    /// Builds a shared HTTP client using `timeout` for connect and a bounded read idle timeout.
    pub fn with_timeout(timeout: Duration) -> Result<Self, AudioStreamError> {
        Client::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout.max(Duration::from_secs(15)))
            .build()
            .map(Self)
            .map_err(|e| AudioStreamError::Fail(Box::new(e)))
    }
}

/// A lazily instantiated HTTP request.
#[derive(Clone, Debug)]
pub struct HttpRequest {
    /// A reqwest client instance used to send the HTTP GET request.
    pub client: Client,
    /// The target URL of the required resource.
    pub request: String,
    /// HTTP header fields to add to any created requests.
    pub headers: HeaderMap,
    /// Content length, used as an upper bound in range requests if known.
    ///
    /// This is only needed for certain domains who expect to see a value like
    /// `range: bytes=0-1023` instead of the simpler `range: bytes=0-` (such as
    /// Youtube).
    pub content_length: Option<u64>,
}

impl HttpRequest {
    #[must_use]
    /// Create a lazy HTTP request.
    pub fn new(client: Client, request: String) -> Self {
        Self::new_with_headers(client, request, HeaderMap::default())
    }

    #[must_use]
    /// Create a lazy HTTP request.
    pub fn new_with_headers(client: Client, request: String, headers: HeaderMap) -> Self {
        HttpRequest {
            client,
            request,
            headers,
            content_length: None,
        }
    }

    #[must_use]
    /// Create a lazy HTTP request from a shared [`HttpClient`] and string header pairs.
    pub fn with_client_headers<I, K, V>(client: &HttpClient, request: String, headers: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            if let (Ok(k), Ok(v)) = (
                HeaderName::from_bytes(name.as_ref().as_bytes()),
                HeaderValue::from_str(value.as_ref()),
            ) {
                map.insert(k, v);
            }
        }
        Self::new_with_headers(client.0.clone(), request, map)
    }

    async fn create_stream(&mut self, offset: Option<u64>) -> Result<HttpStream, AudioStreamError> {
        let mut resp = self.client.get(&self.request).headers(self.headers.clone());

        match (offset, self.content_length) {
            (Some(offset), None) => {
                resp = resp.header(RANGE, format!("bytes={offset}-"));
            },
            (offset, Some(max)) => {
                resp = resp.header(
                    RANGE,
                    format!("bytes={}-{}", offset.unwrap_or(0), max.saturating_sub(1)),
                );
            },
            _ => {},
        }

        let resp = resp
            .send()
            .await
            .map_err(|e| AudioStreamError::Fail(Box::new(e)))?;

        let status = resp.status();
        if !status.is_success() {
            let msg: Box<dyn std::error::Error + Send + Sync + 'static> =
                format!("failed with http status code: {status}").into();
            return Err(AudioStreamError::Fail(msg));
        }

        let requested_offset = offset.unwrap_or(0);
        if requested_offset > 0 && status != StatusCode::PARTIAL_CONTENT {
            let msg: Box<dyn std::error::Error + Send + Sync + 'static> =
                "server ignored byte-range seek request".into();
            return Err(AudioStreamError::Fail(msg));
        }

        if let Some(t) = resp.headers().get(RETRY_AFTER) {
            t.to_str()
                .map_err(|_| {
                    let msg: Box<dyn std::error::Error + Send + Sync + 'static> =
                        "Retry-after field contained non-ASCII data.".into();
                    AudioStreamError::Fail(msg)
                })
                .and_then(|str_text| {
                    str_text.parse().map_err(|_| {
                        let msg: Box<dyn std::error::Error + Send + Sync + 'static> =
                            "Retry-after field was non-numeric.".into();
                        AudioStreamError::Fail(msg)
                    })
                })
                .and_then(|t| Err(AudioStreamError::RetryIn(Duration::from_secs(t))))
        } else {
            let headers = resp.headers();

            let len = if status == StatusCode::PARTIAL_CONTENT {
                headers
                    .get(CONTENT_RANGE)
                    .and_then(|val| val.to_str().ok())
                    .and_then(parse_content_range_total)
            } else {
                headers
                    .get(CONTENT_LENGTH)
                    .and_then(|val| val.to_str().ok())
                    .and_then(|val| val.parse().ok())
            };

            let accepts_ranges = status == StatusCode::PARTIAL_CONTENT
                || headers
                    .get(ACCEPT_RANGES)
                    .and_then(|a| a.to_str().ok())
                    .is_some_and(|a| a.eq_ignore_ascii_case("bytes"));
            let resume = accepts_ranges.then(|| self.clone());

            let stream = Box::new(StreamReader::new(
                resp.bytes_stream().map_err(IoError::other),
            ));

            Ok(HttpStream {
                stream,
                len,
                pos: requested_offset,
                resume,
                seek: Mutex::new(StreamSeekState::Idle),
            })
        }
    }
}

fn parse_content_range_total(header: &str) -> Option<u64> {
    let (_, total) = header.split_once('/')?;
    total.trim().parse().ok()
}

enum StreamSeekState {
    Idle,
    Ready(IoResult<u64>),
    Eof(u64),
    Pending {
        target: u64,
        fut: Pin<Box<dyn Future<Output = Result<HttpStream, AudioStreamError>> + Send>>,
    },
}

#[pin_project]
struct HttpStream {
    #[pin]
    stream: Box<dyn AsyncRead + Send + Sync + Unpin>,
    len: Option<u64>,
    pos: u64,
    resume: Option<HttpRequest>,
    seek: Mutex<StreamSeekState>,
}

impl AsyncRead for HttpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<IoResult<()>> {
        let this = self.project();
        let before = buf.filled().len();
        let res = ready!(AsyncRead::poll_read(this.stream, cx, buf));
        if res.is_ok() {
            *this.pos += (buf.filled().len() - before) as u64;
        }
        Poll::Ready(res)
    }
}

impl AsyncSeek for HttpStream {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> IoResult<()> {
        let target: i128 = match position {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => {
                let Some(total) = self.len else {
                    return Err(IoErrorKind::Unsupported.into());
                };
                i128::from(total) + i128::from(d)
            },
        };
        if target < 0 {
            return Err(IoError::new(
                IoErrorKind::InvalidInput,
                "cannot seek before start of HTTP stream",
            ));
        }
        let target = u64::try_from(target)
            .map_err(|_| IoError::new(IoErrorKind::InvalidInput, "HTTP seek offset overflow"))?;

        if target == self.pos {
            *self.seek.lock() = StreamSeekState::Ready(Ok(target));
            return Ok(());
        }

        if let Some(total) = self.len {
            if target >= total {
                *self.seek.lock() = StreamSeekState::Eof(total);
                return Ok(());
            }
        }

        let Some(mut req) = self.resume.clone() else {
            return Err(IoErrorKind::Unsupported.into());
        };
        *self.seek.lock() = StreamSeekState::Pending {
            target,
            fut: Box::pin(async move { req.create_stream(Some(target)).await }),
        };
        Ok(())
    }

    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<IoResult<u64>> {
        let state = std::mem::replace(&mut *self.seek.lock(), StreamSeekState::Idle);
        match state {
            StreamSeekState::Idle => Poll::Ready(Ok(self.pos)),
            StreamSeekState::Ready(res) => Poll::Ready(res),
            StreamSeekState::Eof(total) => {
                self.stream = Box::new(tokio::io::empty());
                self.pos = total;
                Poll::Ready(Ok(total))
            },
            StreamSeekState::Pending { target, mut fut } => match fut.as_mut().poll(cx) {
                Poll::Pending => {
                    *self.seek.lock() = StreamSeekState::Pending { target, fut };
                    Poll::Pending
                },
                Poll::Ready(Ok(next)) => {
                    self.stream = next.stream;
                    if next.len.is_some() {
                        self.len = next.len;
                    }
                    self.pos = target;
                    Poll::Ready(Ok(target))
                },
                Poll::Ready(Err(err)) => Poll::Ready(Err(IoError::other(err))),
            },
        }
    }
}

#[async_trait]
impl AsyncMediaSource for HttpStream {
    fn is_seekable(&self) -> bool {
        self.resume.is_some()
    }

    async fn byte_len(&self) -> Option<u64> {
        self.len
    }

    async fn try_resume(
        &mut self,
        offset: u64,
    ) -> Result<Box<dyn AsyncMediaSource>, AudioStreamError> {
        if let Some(resume) = &mut self.resume {
            resume
                .create_stream(Some(offset))
                .await
                .map(|a| Box::new(a) as Box<dyn AsyncMediaSource>)
        } else {
            Err(AudioStreamError::Unsupported)
        }
    }
}

#[async_trait]
impl Compose for HttpRequest {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        self.create_stream(None).await.map(|input| {
            let stream = AsyncAdapterStream::new(Box::new(input), 256 * 1024);

            AudioStream {
                input: Box::new(stream) as Box<dyn MediaSource>,
            }
        })
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

impl From<HttpRequest> for Input {
    fn from(val: HttpRequest) -> Self {
        Input::Lazy(Box::new(val))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        constants::test_data::{HTTP_OPUS_TARGET, HTTP_TARGET, HTTP_WEBM_TARGET},
        input::input_tests::*,
    };

    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_track_plays() {
        track_plays_mixed(|| HttpRequest::new(Client::new(), HTTP_TARGET.into())).await;
    }

    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_forward_seek_correct() {
        forward_seek_correct(|| HttpRequest::new(Client::new(), HTTP_TARGET.into())).await;
    }

    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_backward_seek_correct() {
        backward_seek_correct(|| HttpRequest::new(Client::new(), HTTP_TARGET.into())).await;
    }

    // NOTE: this covers youtube audio in a non-copyright-violating way, since
    // those depend on an HttpRequest internally anyhow.
    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_opus_track_plays() {
        track_plays_passthrough(|| HttpRequest::new(Client::new(), HTTP_OPUS_TARGET.into())).await;
    }

    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_opus_forward_seek_correct() {
        forward_seek_correct(|| HttpRequest::new(Client::new(), HTTP_OPUS_TARGET.into())).await;
    }

    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_opus_backward_seek_correct() {
        backward_seek_correct(|| HttpRequest::new(Client::new(), HTTP_OPUS_TARGET.into())).await;
    }

    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_webm_track_plays() {
        track_plays_passthrough(|| HttpRequest::new(Client::new(), HTTP_WEBM_TARGET.into())).await;
    }

    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_webm_forward_seek_correct() {
        forward_seek_correct(|| HttpRequest::new(Client::new(), HTTP_WEBM_TARGET.into())).await;
    }

    #[tokio::test]
    #[ntest::timeout(10_000)]
    async fn http_webm_backward_seek_correct() {
        backward_seek_correct(|| HttpRequest::new(Client::new(), HTTP_WEBM_TARGET.into())).await;
    }
}
