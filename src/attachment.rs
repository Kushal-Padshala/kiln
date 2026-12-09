use anyhow::{Result, ensure};

pub enum Input {
    Files(Vec<String>),
    ClipboardImage(tempfile::TempDir, String),
    Text(String),
}

pub const NATIVE: bool = cfg!(target_os = "macos");

const READ_CLIPBOARD: &str = r#"
ObjC.import("AppKit");
function readClipboard(pb, path) {
    let png = pb.dataForType($.NSPasteboardTypePNG);
    if (png.isNil()) {
        const tiff = pb.dataForType($.NSPasteboardTypeTIFF);
        if (!tiff.isNil()) {
            const bitmap = $.NSBitmapImageRep.imageRepWithData(tiff);
            if (!bitmap.isNil())
                png = bitmap.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}));
        }
    }
    if (!png.isNil()) {
        if (!png.writeToFileAtomically($(path), true)) throw Error("Could not save clipboard image");
        return JSON.stringify({image: true});
    }
    const text = pb.stringForType($.NSPasteboardTypeString);
    return JSON.stringify({text: text.isNil() ? null : ObjC.unwrap(text)});
}
"#;

const PICK_IMAGES: &str = r#"
function run() {
    const app = Application.currentApplication();
    app.includeStandardAdditions = true;
    try {
        const images = app.chooseFile({
            withPrompt: "Attach images to kiln",
            ofType: ["public.png", "public.jpeg", "com.compuserve.gif", "org.webmproject.webp"],
            multipleSelectionsAllowed: true
        });
        return JSON.stringify(images.map(image => image.toString()));
    } catch (err) {
        if (err.errorNumber === -128) return "[]";
        throw err;
    }
}
"#;

async fn script(action: &str, source: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = tokio::process::Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", source, "--"])
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(output.status.success(), "macOS could not {action}");
    Ok(output.stdout)
}

pub async fn paste(number: usize) -> Result<Input> {
    let dir = tempfile::Builder::new().prefix("kiln-clipboard-").tempdir()?;
    let path = dir.path().join(format!("Clipboard image {number}.png"));
    let path = path.to_str().ok_or_else(|| anyhow::anyhow!("Invalid clipboard image path"))?;
    let source = format!("{READ_CLIPBOARD}\nfunction run(args) {{ return readClipboard($.NSPasteboard.generalPasteboard, args[0]); }}");
    let output = script("read the clipboard", &source, &[path]).await?;
    let result: serde_json::Value = serde_json::from_slice(&output)?;
    if result["image"] == true {
        ensure!(std::path::Path::new(path).is_file(), "Clipboard image was not saved");
        let path = path.to_string();
        Ok(Input::ClipboardImage(dir, path))
    } else if let Some(text) = result["text"].as_str().filter(|t| !t.is_empty()) {
        Ok(Input::Text(text.into()))
    } else {
        anyhow::bail!("No image or text on the clipboard");
    }
}

pub async fn choose() -> Result<Input> {
    let output = script("open the image picker", PICK_IMAGES, &[]).await?;
    let paths: Vec<String> = serde_json::from_slice(&output)?;
    ensure!(paths.iter().all(|p| crate::app::is_image(p) && std::path::Path::new(p).is_file()),
        "Choose existing PNG, JPEG, GIF, or WebP images");
    Ok(Input::Files(paths))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn native_clipboard_reads_png_tiff_and_plain_text() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("source.png");
        let attached = dir.path().join("attached.png");
        image::RgbImage::from_pixel(2, 3, image::Rgb([1, 2, 3])).save(&original).unwrap();
        // Use an isolated pasteboard; never overwrite or read the user's clipboard.
        let source = format!("{READ_CLIPBOARD}{}", r#"
function run(args) {
    const pb = $.NSPasteboard.pasteboardWithUniqueName;
    try {
        const [original, attached, mode] = args;
        if (mode === "text") {
            pb.setStringForType($("  line 1\nline 2  "), $.NSPasteboardTypeString);
        } else {
            const image = $.NSImage.alloc.initWithContentsOfFile($(original));
            const data = mode === "tiff" ? image.TIFFRepresentation : $.NSData.dataWithContentsOfFile($(original));
            pb.setDataForType(data, mode === "tiff" ? $.NSPasteboardTypeTIFF : $.NSPasteboardTypePNG);
        }
        return readClipboard(pb, attached);
    } finally { pb.releaseGlobally; }
}
"#);
        for mode in ["png", "tiff", "text"] {
            let output = script("read the test clipboard", &source, &[original.to_str().unwrap(), attached.to_str().unwrap(), mode]).await.unwrap();
            let result: serde_json::Value = serde_json::from_slice(&output).unwrap();
            if mode == "text" {
                assert_eq!(result["text"], "  line 1\nline 2  ");
            } else {
                assert_eq!(result["image"], true);
                assert_eq!(image::image_dimensions(&attached).unwrap(), (2, 3));
            }
        }
    }
}
