//! Taking connections for as long as a listener is there (decision D134). `accept` fails for
//! reasons that pass: a connection aborted before it was taken, or no file descriptor left for a
//! moment. A loop that ended on one would leave a hub, a node, or an endpoint that runs and takes
//! nobody; one that went straight on would spin until the descriptors are back.

use std::time::Duration;

/// How long a failed `accept` waits before the next.
const PAUSE: Duration = Duration::from_millis(100);

/// The next connection `accept` gives, past any error. It may be dropped half way and called
/// again, as `accept` itself may.
pub async fn accepted<T, F: Future<Output = std::io::Result<T>>>(mut accept: impl FnMut() -> F) -> T {
    loop {
        match accept().await {
            Ok(connection) => return connection,
            Err(_) => tokio::time::sleep(PAUSE).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_accept_is_waited_out_not_the_end_of_the_loop() {
        let mut tries = 0;
        let started = std::time::Instant::now();
        let connection = accepted(|| {
            tries += 1;
            std::future::ready(if tries < 3 { Err(std::io::Error::other("no descriptor left")) } else { Ok(tries) })
        })
        .await;
        assert_eq!(connection, 3);
        assert!(started.elapsed() >= PAUSE * 2, "without spinning");
    }
}
