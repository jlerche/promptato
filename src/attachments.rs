use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub const MAX_ATTACHMENTS: usize = 8;
const MAX_TEXT_BYTES: u64 = 256 * 1024;
const MAX_TOTAL_TEXT_BYTES: usize = 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub fn inputs(text: &str, goal: Option<&str>, attachments: &[PathBuf]) -> Result<Vec<Value>> {
    ensure!(
        attachments.len() <= MAX_ATTACHMENTS,
        "Attach at most {MAX_ATTACHMENTS} files."
    );
    let mut input = Vec::new();
    if let Some(goal) = goal {
        ensure!(
            goal.chars().count() <= 4000,
            "Keep the goal to 4,000 characters."
        );
        input.push(json!({"type":"text","text":format!("Work toward this chat goal: {goal}")}));
    }
    if !text.is_empty() {
        input.push(json!({"type":"text","text":text}));
    }

    let mut total_text = 0;
    for path in attachments {
        let name = file_name(path);
        let path = path
            .canonicalize()
            .with_context(|| format!("Could not open {name}"))?;
        let metadata = fs::metadata(&path).with_context(|| format!("Could not read {name}"))?;
        ensure!(metadata.is_file(), "{name} is not a regular file.");
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if matches!(
            extension.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp"
        ) {
            ensure!(
                metadata.len() <= MAX_IMAGE_BYTES,
                "{name} exceeds the 20 MB image limit."
            );
            let path = path
                .to_str()
                .with_context(|| format!("{name} has an unsupported path"))?;
            input.push(json!({"type":"localImage","path":path}));
        } else {
            ensure!(
                metadata.len() <= MAX_TEXT_BYTES,
                "{name} exceeds the 256 KiB text file limit."
            );
            let mut bytes = Vec::new();
            File::open(&path)?
                .take(MAX_TEXT_BYTES + 1)
                .read_to_end(&mut bytes)
                .with_context(|| format!("Could not read {name}"))?;
            ensure!(
                bytes.len() as u64 <= MAX_TEXT_BYTES,
                "{name} exceeds the 256 KiB text file limit."
            );
            let content = std::str::from_utf8(&bytes).with_context(|| {
                format!("Choose an image or UTF-8 text file. {name} is not UTF-8 text")
            })?;
            ensure!(!content.contains('\0'), "{name} is not a text file.");
            total_text += bytes.len();
            ensure!(
                total_text <= MAX_TOTAL_TEXT_BYTES,
                "Text attachments exceed 1 MiB combined."
            );
            input.push(json!({"type":"text","text":format!("Attached file {name}:\n{content}")}));
        }
    }
    ensure!(!input.is_empty(), "Enter a prompt or add an attachment.");
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_text_images_and_goals_as_separate_codex_inputs() {
        let directory = std::env::temp_dir().join(format!(
            "promptato-attachments-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir(&directory).unwrap();
        let text = directory.join("notes.txt");
        let image = directory.join("diagram.png");
        let binary = directory.join("binary.dat");
        fs::write(&text, "example notes").unwrap();
        fs::write(&image, b"image fixture").unwrap();
        fs::write(&binary, b"\xff\x00").unwrap();

        let result = inputs(
            "Review these",
            Some("Improve onboarding"),
            &[text, image.clone()],
        )
        .unwrap();
        assert_eq!(
            result[0]["text"],
            "Work toward this chat goal: Improve onboarding"
        );
        assert_eq!(result[1]["text"], "Review these");
        assert_eq!(result[2]["text"], "Attached file notes.txt:\nexample notes");
        assert_eq!(
            result[3],
            json!({"type":"localImage","path":image.canonicalize().unwrap()})
        );
        assert!(inputs("", None, &[binary]).is_err());
        assert!(inputs("", None, &[]).is_err());

        fs::remove_dir_all(directory).unwrap();
    }
}
