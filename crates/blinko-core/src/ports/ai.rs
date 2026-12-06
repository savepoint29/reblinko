//! Object-safe provider port and runtime-independent terminal stream normalization.

use std::{
    pin::Pin,
    task::{Context, Poll},
};

use async_trait::async_trait;
use futures_core::Stream;

use crate::domain::ai::{AiError, AiProtocol, AiProviderEvent, AiRequest, AiResult};

type EventSource = Pin<Box<dyn Stream<Item = AiResult<AiProviderEvent>> + Send + 'static>>;

/// An owned, Send stream with exactly one terminal Done or Err.
/// Unexpected EOF becomes MalformedStream. Terminal events release the source immediately.
/// Dropping this stream releases the source; adapters must bind upstream I/O to that lifetime.
pub struct AiProviderStream {
    source: Option<EventSource>,
}

impl AiProviderStream {
    pub fn new(source: impl Stream<Item = AiResult<AiProviderEvent>> + Send + 'static) -> Self {
        Self {
            source: Some(Box::pin(source)),
        }
    }
}

impl Stream for AiProviderStream {
    type Item = AiResult<AiProviderEvent>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let Some(source) = this.source.as_mut() else {
            return Poll::Ready(None);
        };
        match source.as_mut().poll_next(context) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(event)) => {
                if matches!(&event, Ok(AiProviderEvent::Done { .. }) | Err(_)) {
                    this.source = None;
                }
                Poll::Ready(Some(event))
            }
            Poll::Ready(None) => {
                this.source = None;
                Poll::Ready(Some(Err(AiError::MalformedStream)))
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        if self.source.is_none() {
            (0, Some(0))
        } else {
            (0, None)
        }
    }
}

impl futures_core::stream::FusedStream for AiProviderStream {
    fn is_terminated(&self) -> bool {
        self.source.is_none()
    }
}

/// Adapter boundary. Use Arc<dyn AiProvider> to share a configured provider.
///
/// Implementations must validate the request and their own capabilities before I/O.
/// Setup failures return Err here; failures after setup are stream Err items.
/// Text/reasoning order is preserved and usage is a cumulative snapshot before Done.
/// The future and stream must own their I/O: dropping either cancels that stage, without
/// detached upstream work. Timeout/HTTP status parsing and actual cancellation are P6.2
/// adapter responsibilities, not a claim that this port alone cancels network requests.
#[async_trait]
pub trait AiProvider: Send + Sync {
    fn protocol(&self) -> AiProtocol;

    async fn stream(&self, request: AiRequest) -> AiResult<AiProviderStream>;
}
