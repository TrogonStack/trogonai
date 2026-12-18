use super::{Record, responses::Observer};
use axum::body::{Body, Bytes};
use http_body::{Body as HttpBody, Frame, SizeHint};
use std::{
    pin::Pin,
    task::{Context, Poll},
};

struct ObservedBody {
    inner: Body,
    record: Option<Record>,
    parser: Option<Observer>,
    fallback: &'static str,
}

pub(super) fn observe(inner: Body, record: Record, parser: Option<Observer>, fallback: &'static str) -> Body {
    let mut body = ObservedBody {
        inner,
        record: Some(record),
        parser,
        fallback,
    };
    if body.is_end_stream() {
        body.finish();
    }
    Body::new(body)
}

impl ObservedBody {
    fn end_early(&mut self, reason: &'static str) {
        if let Some(mut record) = self.record.take() {
            let mut outcome = self
                .parser
                .as_ref()
                .and_then(Observer::terminal_failure)
                .unwrap_or_else(|| super::Outcome::empty(reason));
            outcome.first_chunk = self.parser.as_ref().and_then(Observer::first_chunk);
            record.close(outcome, Some(reason));
        }
    }

    fn finish(&mut self) {
        if let Some(record) = self.record.take() {
            if let Some(parser) = self.parser.take() {
                record.parsed(parser.finish());
            } else {
                record.finish(self.fallback);
            }
        }
    }
}

impl Drop for ObservedBody {
    fn drop(&mut self) {
        self.end_early("cancelled");
    }
}

impl HttpBody for ObservedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let frame = Pin::new(&mut self.inner).poll_frame(context);
        match &frame {
            Poll::Ready(Some(Ok(frame))) => {
                let this = self.as_mut().get_mut();
                if let Some(bytes) = frame.data_ref()
                    && let Some(parser) = &mut this.parser
                    && let Some(record) = &this.record
                {
                    let inference = record.context.get::<super::Call>().and_then(|call| call.get());
                    parser.push_with(bytes, |now, previous| {
                        if let Some(inference) = inference {
                            inference.chunk(now, previous, &record.signals);
                        }
                    });
                }
                if self.inner.is_end_stream() {
                    self.finish();
                }
            }
            Poll::Ready(None) => self.finish(),
            Poll::Ready(Some(Err(_))) => self.end_early("interrupted"),
            Poll::Pending => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
