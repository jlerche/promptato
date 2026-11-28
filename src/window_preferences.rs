use std::fs;
use std::path::PathBuf;

use gpui_kit::{App, Bounds, Pixels, Size, px, size};
use serde_json::{Value, json};

pub const MIN_SIZE: Size<Pixels> = Size {
    width: px(420.),
    height: px(360.),
};

#[derive(Clone, Copy)]
pub struct WindowPreferences {
    pub size: Size<Pixels>,
    pub maximized: bool,
}

impl Default for WindowPreferences {
    fn default() -> Self {
        Self {
            size: size(px(960.), px(640.)),
            maximized: false,
        }
    }
}

impl WindowPreferences {
    pub fn load() -> Self {
        let Some(value) = path()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            return Self::default();
        };
        let (Some(width), Some(height)) = (value["width"].as_f64(), value["height"].as_f64())
        else {
            return Self::default();
        };
        if !(1. ..=100_000.).contains(&width) || !(1. ..=100_000.).contains(&height) {
            return Self::default();
        }
        Self {
            size: size(px(width as f32), px(height as f32)),
            maximized: value["maximized"].as_bool().unwrap_or(false),
        }
    }

    pub fn bounds(self, cx: &App) -> Bounds<Pixels> {
        let mut size = size(
            self.size.width.max(MIN_SIZE.width),
            self.size.height.max(MIN_SIZE.height),
        );
        if let Some(display) = cx.primary_display() {
            let display = display.bounds().size;
            size.width = size.width.min(display.width);
            size.height = size.height.min(display.height);
        }
        Bounds::centered(None, size, cx)
    }

    pub fn save(self) -> anyhow::Result<()> {
        let Some(path) = path() else {
            return Ok(());
        };
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let data = json!({
            "width": self.size.width.to_f64(),
            "height": self.size.height.to_f64(),
            "maximized": self.maximized,
        });
        fs::write(&temporary, serde_json::to_vec_pretty(&data)?)?;
        fs::rename(temporary, path)?;
        Ok(())
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("promptato").join("window.json"))
}
