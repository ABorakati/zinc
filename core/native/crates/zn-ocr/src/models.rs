//! The recognition models Zinc downloads for computers without a recogniser of their own: PP-OCR
//! by PaddlePaddle (Apache-2.0), run by [`crate::paddle`].
//!
//! Every file is pinned to one commit and checked against its SHA-256, after the download and
//! again before it is loaded. A file that does not match is deleted.

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::{CoreError, CoreResult};

#[cfg(not(target_arch = "wasm32"))]
use crate::paddle::{DetParams, PaddleOcrModels};

/// One file of a model set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFile {
    /// Its name in the models folder.
    pub name: &'static str,
    pub url: &'static str,
    /// Lowercase hex.
    pub sha256: &'static str,
    pub bytes: u64,
}

/// The line finder, the line reader, and the list of characters the reader knows.
pub const FILES: &[ModelFile] = &[
    ModelFile {
        name: "det.onnx",
        url: "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_det_onnx/resolve/28fe5895c24fd108c19eb3e8479f4ab385fbfc62/inference.onnx",
        sha256: "d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e",
        bytes: 9_880_512,
    },
    ModelFile {
        name: "rec.onnx",
        url: "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/resolve/b8f84f0b80c529de40b4fbb3544b84fa7233a513/inference.onnx",
        sha256: "5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634",
        bytes: 21_159_378,
    },
    ModelFile {
        name: "rec.yml",
        url: "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/resolve/b8f84f0b80c529de40b4fbb3544b84fa7233a513/inference.yml",
        sha256: "ab078671bb49f06228eadccd34f1bb501e157f7a047095ffb943ba81512c77d1",
        bytes: 150_579,
    },
];

/// The size of the whole download.
pub fn download_bytes() -> u64 {
    FILES.iter().map(|file| file.bytes).sum()
}

/// The characters listed under `character_dict:` in a PaddleOCR `inference.yml`, in order.
pub fn character_list(yml: &str) -> Vec<String> {
    let mut lines = yml.lines();
    if !lines.any(|line| line.trim_start_matches(' ') == "character_dict:") {
        return Vec::new();
    }
    lines
        .map_while(|line| line.trim_start_matches(' ').strip_prefix("- "))
        .map(|value| {
            match value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
                Some(quoted) => quoted.replace("''", "'"),
                None => value.to_owned(),
            }
        })
        .collect()
}

/// Where the app keeps the models, and where the `pdf_edit` tool looks for them: in Zinc's
/// settings folder.
#[cfg(not(target_arch = "wasm32"))]
pub fn default_dir() -> Option<PathBuf> {
    use zn_base::util::platform_dirs::{DirInput, config_dir, config_dir_override};
    let base = config_dir_override().or_else(|| {
        let dir = config_dir(&DirInput::default());
        (!dir.is_empty()).then(|| PathBuf::from(dir).join("zotero-next-gpui"))
    })?;
    Some(base.join("models").join("pp-ocrv6-small"))
}

/// Whether every file is there at its full size. [`load`] also checks the contents.
#[cfg(not(target_arch = "wasm32"))]
pub fn installed(dir: &Path) -> bool {
    FILES.iter().all(|file| {
        std::fs::metadata(dir.join(file.name)).is_ok_and(|m| m.is_file() && m.len() == file.bytes)
    })
}

/// Put `files` into `dir`, asking `fetch` to download each one that is not already there intact.
#[cfg(not(target_arch = "wasm32"))]
pub fn install(
    dir: &Path,
    files: &[ModelFile],
    fetch: impl Fn(&ModelFile, &Path) -> CoreResult<()>,
) -> CoreResult<()> {
    std::fs::create_dir_all(dir)
        .map_err(|e| CoreError::Io(format!("cannot create {}: {e}", dir.display())))?;
    for file in files {
        let path = dir.join(file.name);
        if read_checked(&path, file).is_ok() {
            continue;
        }
        let part = dir.join(format!("{}.download", file.name));
        let fetched = fetch(file, &part)
            .and_then(|()| read_checked(&part, file).map(drop))
            .and_then(|()| {
                std::fs::rename(&part, &path)
                    .map_err(|e| CoreError::Io(format!("cannot save {}: {e}", path.display())))
            });
        if fetched.is_err() {
            // Gone already when the check deleted it.
            std::fs::remove_file(&part).ok();
            return fetched;
        }
    }
    Ok(())
}

/// The bytes of a model file, deleting it if it is not the file that was asked for.
#[cfg(not(target_arch = "wasm32"))]
fn read_checked(path: &Path, file: &ModelFile) -> CoreResult<Vec<u8>> {
    let bytes = std::fs::read(path)
        .map_err(|e| CoreError::Io(format!("cannot read {}: {e}", path.display())))?;
    if bytes.len() as u64 != file.bytes || zn_base::util::sha256::sha256_hex(&bytes) != file.sha256 {
        std::fs::remove_file(path).ok();
        return Err(CoreError::InvalidInput(format!(
            "{} is damaged or incomplete, so it was deleted",
            file.name
        )));
    }
    Ok(bytes)
}

/// Delete the installed models.
#[cfg(not(target_arch = "wasm32"))]
pub fn remove(dir: &Path) -> CoreResult<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(CoreError::Io(format!("cannot remove {}: {e}", dir.display())))
        }
        _ => Ok(()),
    }
}

/// `PostProcess` settings from PP-OCRv6 `det` `inference.yml`.
#[cfg(not(target_arch = "wasm32"))]
pub const PP_OCRV6_DET_PARAMS: DetParams = DetParams {
    threshold: 0.2,
    box_threshold: 0.45,
    unclip_ratio: 1.4,
};

/// Verified in-memory bytes of the installed PP-OCRv6 model files.
#[cfg(not(target_arch = "wasm32"))]
pub struct VerifiedPaddleFiles {
    pub det_onnx: Vec<u8>,
    pub rec_onnx: Vec<u8>,
    pub rec_yml: Vec<u8>,
}

/// Read and SHA-256 verify the installed PP-OCRv6 files in `dir`, deleting any damaged file.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_verified_files(dir: &Path) -> CoreResult<VerifiedPaddleFiles> {
    let [det, rec, yml] = FILES else {
        return Err(CoreError::InvalidInput("unexpected model set".into()));
    };
    let det_onnx = read_checked(&dir.join(det.name), det)?;
    let rec_onnx = read_checked(&dir.join(rec.name), rec)?;
    let rec_yml = read_checked(&dir.join(yml.name), yml)?;
    Ok(VerifiedPaddleFiles {
        det_onnx,
        rec_onnx,
        rec_yml,
    })
}

/// Load the installed models, checking each file first.
#[cfg(not(target_arch = "wasm32"))]
pub fn load(dir: &Path) -> CoreResult<PaddleOcrModels> {
    let files = read_verified_files(dir)?;
    let characters = character_list(&String::from_utf8_lossy(&files.rec_yml)).join("\n");
    let mut models = PaddleOcrModels::from_bytes(&files.det_onnx, &files.rec_onnx, None, &characters)?;
    models.set_detection(PP_OCRV6_DET_PARAMS);
    Ok(models)
}

/// The models in [`default_dir`], `None` when they are not installed or cannot be loaded.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_installed() -> Option<PaddleOcrModels> {
    let dir = default_dir()?;
    installed(&dir).then(|| load(&dir).ok()).flatten()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    const HELLO: ModelFile = ModelFile {
        name: "hello.bin",
        url: "unused",
        // SHA-256 of "hello"
        sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        bytes: 5,
    };

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zn-ocr-models-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir
    }

    #[test]
    fn a_wrong_or_partial_download_is_deleted_and_an_intact_file_is_not_fetched_again() {
        let dir = scratch("install");
        for wrong in [&b"hell"[..], b"jello", b"hello, world"] {
            let got = install(&dir, &[HELLO], |_, to| {
                std::fs::write(to, wrong).map_err(|e| CoreError::Io(e.to_string()))
            });
            assert!(got.is_err());
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "nothing is left behind");
        }
        // A broken connection leaves a partial file and an error.
        let got = install(&dir, &[HELLO], |_, to| {
            std::fs::write(to, b"he").unwrap();
            Err(CoreError::Io("connection reset".into()))
        });
        assert!(got.is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        install(&dir, &[HELLO], |_, to| {
            std::fs::write(to, b"hello").map_err(|e| CoreError::Io(e.to_string()))
        })
        .unwrap();
        install(&dir, &[HELLO], |_, _| panic!("already there")).unwrap();

        // Damaged afterwards: deleted when read, so it is never loaded.
        std::fs::write(dir.join(HELLO.name), b"jello").unwrap();
        assert!(read_checked(&dir.join(HELLO.name), &HELLO).is_err());
        assert!(!dir.join(HELLO.name).exists());
        remove(&dir).unwrap();
        remove(&dir).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn the_character_list_keeps_quotes_wide_spaces_and_order() {
        let yml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '!'\n  - ''''\n  - '1'\n  - \u{3000}\n  - é\nOther:\n  - not\n";
        assert_eq!(character_list(yml), ["!", "'", "1", "\u{3000}", "é"]);
        assert_eq!(character_list(&yml.replace('\n', "\r\n")), ["!", "'", "1", "\u{3000}", "é"]);
        assert!(character_list("PostProcess:\n  name: x\n").is_empty());
    }

    /// Any list written as the model files write one comes back unchanged, and any other text
    /// is read without a panic.
    #[test]
    fn character_list_round_trips_random_lists_and_survives_random_text() {
        const CHARS: [char; 12] = ['a', '\'', '-', ' ', ':', '#', '"', '\\', 'é', '中', '\u{3000}', '🙂'];
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |below: usize| {
            // xorshift64: a fixed seed, so a failure repeats.
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        for _ in 0..5_000 {
            let list: Vec<String> = (0..next(6))
                .map(|_| (0..1 + next(3)).map(|_| CHARS[next(CHARS.len())]).collect())
                .collect();
            let mut yml = String::from("PostProcess:\n  character_dict:\n");
            for value in &list {
                yml.push_str(&format!("  - '{}'\n", value.replace('\'', "''")));
            }
            yml.push_str("Other: 1\n");
            assert_eq!(character_list(&yml), list, "{yml:?}");

            let cut: String = yml.chars().take(next(yml.chars().count() + 1)).collect();
            let noise: String = (0..next(40)).map(|_| CHARS[next(CHARS.len())]).collect();
            for text in [format!("{cut}{noise}"), format!("character_dict:\n- {noise}")] {
                assert!(character_list(&text).len() <= text.lines().count());
            }
        }
    }

    #[test]
    fn the_pinned_files_name_one_commit_each() {
        for file in FILES {
            assert_eq!(file.sha256.len(), 64);
            let commit = file.url.split("/resolve/").nth(1).and_then(|rest| rest.split('/').next());
            assert_eq!(commit.map(str::len), Some(40), "{}", file.url);
        }
    }
}
