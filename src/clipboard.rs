use anyhow::Result;

#[cfg(not(target_os = "macos"))]
pub(crate) fn read_image() -> Result<Option<Vec<u8>>> {
    anyhow::bail!("reading images from the local clipboard is currently supported only on macOS")
}

#[cfg(target_os = "macos")]
pub(crate) fn read_image() -> Result<Option<Vec<u8>>> {
    objc2::rc::autoreleasepool(|_| {
        let board = objc2_app_kit::NSPasteboard::generalPasteboard();
        let generation = board.changeCount();
        let image = mac::from_board(&board)?;
        anyhow::ensure!(
            board.changeCount() == generation,
            "the clipboard changed while reading the image; paste again"
        );
        Ok(image)
    })
}

#[cfg(target_os = "macos")]
mod mac {
    use std::fs::File;
    use std::io::Read;
    use std::path::Path;

    use anyhow::{Context, Result, ensure};
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard};
    use objc2_foundation::{NSData, NSDictionary, NSString, NSURL};

    const MAX_BYTES: usize = 32 * 1024 * 1024;
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

    fn to_png(data: &NSData) -> Result<Vec<u8>> {
        ensure!(
            data.len() <= MAX_BYTES,
            "the image exceeds 32 MiB; reduce its size before pasting"
        );
        let bitmap = NSBitmapImageRep::imageRepWithData(data)
            .context("could not decode the image on the clipboard")?;
        let (w, h) = (bitmap.pixelsWide(), bitmap.pixelsHigh());
        ensure!(
            w > 0 && h > 0 && w.saturating_mul(h) <= 40_000_000,
            "the image has invalid dimensions or more than 40 million pixels"
        );
        // Pasteboard data and our own file snapshot are immutable while inspected.
        if unsafe { data.as_bytes_unchecked() }.starts_with(PNG) {
            return Ok(data.to_vec());
        }
        // No properties are supplied, so no untyped Objective-C values cross the FFI.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .context("could not convert the image to PNG")?;
        ensure!(
            png.len() <= MAX_BYTES,
            "the converted PNG exceeds 32 MiB; reduce the image size before pasting"
        );
        Ok(png.to_vec())
    }

    fn from_file_url(value: &NSString) -> Result<Option<Vec<u8>>> {
        let Some(url) = NSURL::URLWithString(value).filter(|u| u.isFileURL()) else {
            return Ok(None);
        };
        let path = url.path().context("invalid local file URL")?.to_string();
        let path = Path::new(&path);
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "tif" | "tiff" | "webp" | "gif" | "heic" | "heif" | "bmp"
        ) {
            return Ok(None);
        }
        // Check before opening: a named pipe with an image suffix must not block paste.
        let meta = path
            .metadata()
            .context("could not inspect the copied image file")?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_BYTES as u64,
            "the image must be a regular file no larger than 32 MiB"
        );
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(Some(to_png(&NSData::with_bytes(&bytes))?))
    }

    pub(super) fn from_board(board: &NSPasteboard) -> Result<Option<Vec<u8>>> {
        // Finder can also offer an icon preview: prefer the actual copied file.
        if let Some(url) = board.stringForType(&NSString::from_str("public.file-url")) {
            return from_file_url(&url);
        }
        for kind in [
            "public.png",
            "public.jpeg",
            "public.tiff",
            "org.webmproject.webp",
        ] {
            if let Some(data) = board.dataForType(&NSString::from_str(kind)) {
                return Ok(Some(to_png(&data)?));
            }
        }
        Ok(None)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        const RED_PIXEL: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0\x90\x77\x53\xde\0\0\0\x0cIDAT\x78\x9c\x63\xf8\xcf\xc0\0\0\x03\x01\x01\0\xc9\xfe\x92\xef\0\0\0\0IEND\xae\x42\x60\x82";

        #[test]
        fn native_pasteboard_handles_png_tiff_and_text_without_using_general_clipboard() {
            objc2::rc::autoreleasepool(|_| {
                let board = NSPasteboard::pasteboardWithUniqueName();
                board.clearContents();
                let png = NSData::with_bytes(RED_PIXEL);
                assert!(board.setData_forType(Some(&png), &NSString::from_str("public.png")));
                assert_eq!(from_board(&board).unwrap().unwrap(), RED_PIXEL);

                let bitmap = NSBitmapImageRep::imageRepWithData(&png).unwrap();
                let tiff = unsafe {
                    bitmap.representationUsingType_properties(
                        NSBitmapImageFileType::TIFF,
                        &NSDictionary::new(),
                    )
                }
                .unwrap();
                board.clearContents();
                assert!(board.setData_forType(Some(&tiff), &NSString::from_str("public.tiff")));
                assert!(from_board(&board).unwrap().unwrap().starts_with(PNG));

                board.clearContents();
                assert!(board.setString_forType(
                    &NSString::from_str("/tmp/not-a-file-url.png"),
                    &NSString::from_str("public.utf8-plain-text")
                ));
                assert!(from_board(&board).unwrap().is_none());
                board.clearContents();
            });
        }

        /// Run under the local PTY/OpenSSH fixture in tests/loopback.py.
        #[test]
        #[ignore = "requires an isolated SSH peer and a controlling terminal"]
        fn loopback_session() {
            let board = NSPasteboard::pasteboardWithUniqueName();
            board.clearContents();
            assert!(board.setData_forType(
                Some(&NSData::with_bytes(RED_PIXEL)),
                &NSString::from_str("public.png")
            ));
            let cwd = std::env::var("CLIP_TEST_CWD").unwrap();
            let status = crate::connect("fixture", Some(&cwd), || {
                objc2::rc::autoreleasepool(|_| from_board(&board))
            })
            .unwrap();
            board.clearContents();
            assert_eq!(status, std::process::ExitCode::SUCCESS);
        }

        #[test]
        fn finder_url_reads_image_not_path_text() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("a b.png");
            std::fs::write(&file, RED_PIXEL).unwrap();
            let url = format!("file://{}/a%20b.png", dir.path().display());
            assert_eq!(
                from_file_url(&NSString::from_str(&url)).unwrap().unwrap(),
                RED_PIXEL
            );
            assert!(
                from_file_url(&NSString::from_str("https://example.invalid/image.png"))
                    .unwrap()
                    .is_none()
            );
        }
    }
}
