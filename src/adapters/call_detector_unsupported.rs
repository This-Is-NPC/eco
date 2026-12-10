//! Calls cannot be detected on this platform yet: the seam says so whenever
//! it is used, and never silently finds none.

use futures::future::BoxFuture;

use crate::ports::{CallDetectError, CallDetector, DetectedCall};

pub struct NoCalls;

impl CallDetector for NoCalls {
    fn active(&self) -> BoxFuture<'static, Result<Vec<DetectedCall>, CallDetectError>> {
        Box::pin(async { Err(CallDetectError::Unsupported) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn there_is_no_detector_here_and_it_says_so() {
        assert_eq!(
            NoCalls.active().await.unwrap_err(),
            CallDetectError::Unsupported
        );
    }
}
