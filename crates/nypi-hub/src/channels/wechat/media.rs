//! Receive only the authorized user's files, from the official CDN without bearer headers.
use aes::cipher::{BlockDecrypt, KeyInit};
use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use nypi_core::attachments::{MAX_UPLOAD_BYTES, UserAttachment};
use nypi_core::config::Paths;
use reqwest::{Client, Url};
use serde_json::Value;

const CDN: &str = "https://novac2c.cdn.weixin.qq.com/c2c/download";

/// iLink represents a 128-bit media key as raw bytes or ASCII hex, both wrapped in base64.
fn key_hex(hex: &[u8]) -> Result<[u8; 16]> {
    let bad = || anyhow!("invalid WeChat media key");
    ensure!(hex.len() == 32, "invalid WeChat media key");
    let mut key = [0; 16];
    for (byte, pair) in key.iter_mut().zip(hex.chunks_exact(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).map_err(|_| bad())?, 16).map_err(|_| bad())?;
    }
    Ok(key)
}

fn decrypt(data: &mut Vec<u8>, key: [u8; 16]) -> Result<()> {
    ensure!(!data.is_empty() && data.len().is_multiple_of(16), "incomplete encrypted WeChat file");
    let cipher = aes::Aes128::new((&key).into());
    for block in data.chunks_exact_mut(16) {
        cipher.decrypt_block(block.into());
    }
    let pad = *data.last().unwrap() as usize;
    ensure!(
        (1..=16).contains(&pad) && data[data.len() - pad..].iter().all(|b| usize::from(*b) == pad),
        "invalid WeChat media padding"
    );
    data.truncate(data.len() - pad);
    Ok(())
}

pub(super) async fn receive(paths: &Paths, client: &Client, item: &Value) -> Result<UserAttachment> {
    let image = item["type"] == 2;
    let part = &item[if image { "image_item" } else { "file_item" }];
    let media = &part["media"];
    let url = if let Some(full) = media["full_url"].as_str().filter(|s| !s.is_empty()) {
        let url = Url::parse(full).map_err(|_| anyhow!("invalid WeChat media URL"))?;
        ensure!(
            url.scheme() == "https"
                && url.host_str().is_some_and(|h| h.ends_with(".cdn.weixin.qq.com"))
                && url.username().is_empty()
                && url.password().is_none()
                && url.port().is_none(),
            "unknown WeChat media origin"
        );
        url
    } else {
        let mut url = Url::parse(CDN)?;
        url.query_pairs_mut().append_pair("encrypted_query_param", super::api::field(media, "encrypt_query_param")?);
        url
    };
    let mut bytes = super::api::bytes(client.get(url), MAX_UPLOAD_BYTES as usize + 16).await?;
    if let Some(hex) = part["aeskey"].as_str().filter(|k| !k.is_empty()) {
        decrypt(&mut bytes, key_hex(hex.as_bytes())?)?;
    } else if let Some(raw) = media["aes_key"].as_str().filter(|k| !k.is_empty()) {
        let decoded = STANDARD.decode(raw).map_err(|_| anyhow!("invalid WeChat media key"))?;
        let key = if decoded.len() == 32 {
            key_hex(&decoded)?
        } else {
            decoded.try_into().map_err(|_| anyhow!("invalid WeChat media key"))?
        };
        decrypt(&mut bytes, key)?;
    } else {
        ensure!(image, "missing WeChat file key");
    }
    let name = part["file_name"].as_str().unwrap_or(if image { "image" } else { "file" });
    super::super::store_attachment(paths, name.into(), bytes).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncrypt;

    /// A known file survives the protocol's encryption and invalid padding refuses the attachment.
    #[test]
    fn encrypted_files_require_a_complete_key_and_padding() {
        let key = key_hex(b"000102030405060708090a0b0c0d0e0f").unwrap();
        assert!(key_hex(b"short").is_err());
        let cipher = aes::Aes128::new((&key).into());
        let mut file = b"plain text".to_vec();
        file.resize(16, 6);
        cipher.encrypt_block(file.as_mut_slice().into());
        decrypt(&mut file, key).unwrap();
        assert_eq!(file, b"plain text");
        let mut wrong_padding = [0u8; 16];
        cipher.encrypt_block((&mut wrong_padding).into());
        assert!(decrypt(&mut wrong_padding.to_vec(), key).is_err());
        assert!(decrypt(&mut vec![0; 15], key).is_err());
    }
}
