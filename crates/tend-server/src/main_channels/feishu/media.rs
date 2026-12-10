use super::{Feishu, is_id};
use crate::main_channels::{DeliveryUnsupported, IncomingFile};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

const IMAGE_LIMIT: u64 = 10 * 1024 * 1024;
const FILE_LIMIT: u64 = 30 * 1024 * 1024;
pub(super) const DOWNLOAD_LIMIT: u64 = 100 * 1024 * 1024;

struct Download(PathBuf);
impl Download {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("tend-feishu-dm-{}", protocol::new_id()));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Download {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some("webp");
    }
    if bytes.starts_with(b"BM") {
        return Some("bmp");
    }
    None
}

pub(super) fn media_nodes(body: &Value) -> Vec<&Value> {
    // Feishu returns either a rendered language or a localized dictionary.
    let has_content = |post: &Value| post["content"].is_array() || post["content_v2"].is_array();
    let post = if has_content(body) {
        Some(body)
    } else {
        body.get("zh_cn")
            .filter(|p| has_content(p))
            .or_else(|| body.get("en_us"))
            .filter(|p| has_content(p))
            .or_else(|| body.as_object()?.values().find(|v| has_content(v)))
    };
    fn images(content: &Value) -> Vec<&Value> {
        content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_array)
            .flatten()
            .filter(|node| node["tag"] == "img")
            .collect()
    }
    let Some(post) = post else { return Vec::new() };
    let primary = images(&post["content"]);
    // These are two representations of the same post, not separate rows.
    if primary.is_empty() {
        images(&post["content_v2"])
    } else {
        primary
    }
}

pub(super) fn download_original_image(
    reader: &crate::feishu::Reader,
    id: &str,
    node: &Value,
    position: &str,
    remaining: u64,
) -> Option<IncomingFile> {
    let key = node["image_key"]
        .as_str()
        .filter(|key| is_id(key, "img_"))?;
    if remaining == 0
        || node["file_size"]
            .as_u64()
            .or_else(|| node["file_size"].as_str()?.parse().ok())
            .is_some_and(|n| n > remaining)
    {
        return None;
    }
    let tmp = Download::new().ok()?;
    if !reader.download_message_image(id, key, &tmp.0, "resource.bin") {
        return None;
    }
    let path = tmp.0.join("resource.bin");
    if path.metadata().ok()?.len() > remaining {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let extension = image_extension(&bytes)?;
    Some(IncomingFile {
        name: format!("feishu-forward-{position}.{extension}"),
        bytes,
    })
}

impl Feishu {
    pub(super) fn incoming_files(&self, raw: &Value, id: &str) -> Result<Vec<IncomingFile>> {
        let ty = &raw["msg_type"];
        if ty == "text" {
            return Ok(vec![]);
        }
        let json = raw["body"]["content"]
            .as_str()
            .context("missing Feishu attachment content")?;
        let body: Value = serde_json::from_str(json)?;
        let nodes = if ty == "post" {
            media_nodes(&body)
        } else {
            vec![&body]
        };
        let mut files = Vec::with_capacity(nodes.len());
        for node in nodes {
            let image = ty == "image" || node["tag"] == "img";
            let kind = if image { "image" } else { "file" };
            let key_field = if image { "image_key" } else { "file_key" };
            let key = node[key_field]
                .as_str()
                .filter(|k| is_id(k, if image { "img_" } else { "file_" }))
                .context("missing Feishu resource key")?;
            let bytes = node["file_size"]
                .as_u64()
                .or_else(|| node["file_size"].as_str()?.parse().ok());
            if bytes.is_some_and(|n| n > DOWNLOAD_LIMIT) {
                return Err(DeliveryUnsupported(
                    "飞书接口只能读取 100 MiB 以内的消息附件，请拆分后重发。".into(),
                )
                .into());
            }
            let tmp = Download::new()?;
            let resource = format!("/open-apis/im/v1/messages/{id}/resources/{key}");
            self.run(
                &[
                    "api",
                    "GET",
                    &resource,
                    "--as",
                    "bot",
                    "--params",
                    &json!({"type":kind}).to_string(),
                    "--output",
                    "resource.bin",
                ],
                Some(&tmp.0),
                None,
            )?;
            let path = tmp.0.join("resource.bin");
            if path.metadata()?.len() > DOWNLOAD_LIMIT {
                return Err(DeliveryUnsupported("飞书附件超过 100 MiB。".into()).into());
            }
            let bytes = fs::read(path)?;
            let name = node["file_name"]
                .as_str()
                .filter(|name| crate::chat_uploads::valid_name(name))
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if image {
                        format!(
                            "image-{}.{}",
                            files.len() + 1,
                            image_extension(&bytes).unwrap_or("bin")
                        )
                    } else {
                        "attachment.bin".into()
                    }
                });
            files.push(IncomingFile { name, bytes });
        }
        Ok(files)
    }

    pub(super) fn upload_file(&self, name: &str, path: &Path) -> Result<(&'static str, Value)> {
        let length = path.metadata()?.len();
        if length == 0 || length > FILE_LIMIT {
            return Err(DeliveryUnsupported("飞书原生附件须非空且不超过 30 MiB。".into()).into());
        }
        let bytes = fs::read(path)?;
        if length <= IMAGE_LIMIT && image_extension(&bytes).is_some() {
            // Open Platform applies additional dimension/format restrictions to
            // image messages. In that case send the original bytes as a file.
            if let Ok(data) = self.json(
                &[
                    "im",
                    "images",
                    "create",
                    "--as",
                    "bot",
                    "--data",
                    r#"{"image_type":"message"}"#,
                    "--file",
                    "image=-",
                ],
                Some(&bytes),
            ) {
                let key = data["image_key"]
                    .as_str()
                    .filter(|k| is_id(k, "img_"))
                    .context("missing Feishu image upload receipt")?;
                return Ok(("image", json!({"image_key":key})));
            }
        }
        let fields = json!({"file_type":"stream","file_name":name});
        let data = self.json(
            &[
                "im",
                "files",
                "create",
                "--as",
                "bot",
                "--data",
                &fields.to_string(),
                "--file",
                "file=-",
            ],
            Some(&bytes),
        )?;
        let key = data["file_key"]
            .as_str()
            .context("missing Feishu file upload receipt")?;
        ensure!(is_id(key, "file_"), "invalid Feishu file upload receipt");
        Ok(("file", json!({"file_key":key})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn images_inside_localized_rich_text_preserve_order() {
        let body = json!({"en_us":{"content":[[{"tag":"text","text":"first"},{"tag":"img","image_key":"img_a"}],[{"tag":"img","image_key":"img_b"}]]}});
        let keys: Vec<_> = media_nodes(&body)
            .into_iter()
            .map(|n| n["image_key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["img_a", "img_b"]);
        assert_eq!(image_extension(b"RIFFxxxxWEBP"), Some("webp"));
        assert_eq!(image_extension(b"random jpeg file"), None);
    }
}
