//! A response's body read only up to a limit (decision D134): the one reader for every body the
//! tools and MCP take from a server. `Response::bytes`, `text`, and `json` hold whatever the
//! server sends, so a limit checked after them has already been passed.

/// At most `limit` bytes of the body, and whether there was more. What is over the limit is never
/// asked for: the response is dropped there.
pub(crate) async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<(Vec<u8>, bool), reqwest::Error> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let room = limit - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            return Ok((body, true));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, false))
}
