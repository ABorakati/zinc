//! The Word add-in that this computer's Word loads: where it is, and whether it follows the switch
//! for other AI apps (`ai_apps`).
//!
//! An add-in that was installed from Settings is a copy beside the program, so an update of Zinc
//! leaves the old one in place until it is reinstalled.

#[cfg(any(target_os = "windows", test))]
use std::path::Path;

/// The add-in's class. `word/install.ps1` registers the DLL below it.
#[cfg(target_os = "windows")]
const CODEBASE_KEY: &str =
    r"HKCU\Software\Classes\CLSID\{D2A7E6B4-3C19-4F5E-9A08-71B6C4E2F853}\InprocServer32";

/// `AiApps.OffCode` in `word/addin/AiApps.cs`: an add-in whose DLL holds it asks the switch.
#[cfg(any(target_os = "windows", test))]
const FOLLOWS_AI_SWITCH: &str = "OTHER_AI_APPS_OFF";

/// Address of the add-in's DLL as it is registered. Word cannot run another one: the add-in is only
/// installed while Word is closed.
#[cfg(target_os = "windows")]
pub fn registered_codebase() -> Option<String> {
    let (code, out) = crate::integrations::run_hidden("reg", &["query", CODEBASE_KEY, "/v", "CodeBase"]);
    (code == 0).then(|| parse_reg_value(&out, "CodeBase")).flatten()
}

/// Do the AI tools of the registered add-in follow the switch for other AI apps? `None` if there is
/// no add-in or its file cannot be read.
pub fn follows_ai_switch() -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        let dll = parse_file_uri_windows_path(&registered_codebase()?);
        dll_follows_ai_switch(Path::new(&dll))
    }
    #[cfg(not(target_os = "windows"))]
    None
}

/// .NET keeps the texts of a program in its file as UTF-16.
#[cfg(any(target_os = "windows", test))]
fn dll_follows_ai_switch(dll: &Path) -> Option<bool> {
    let bytes = std::fs::read(dll).ok()?;
    let sign: Vec<u8> = FOLLOWS_AI_SWITCH.encode_utf16().flat_map(u16::to_le_bytes).collect();
    Some(bytes.windows(sign.len()).any(|part| part == sign))
}

/// The value `name` in what `reg.exe query` prints.
#[cfg(any(target_os = "windows", test))]
fn parse_reg_value(output: &str, name: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.get(name.len()..).filter(|_| {
            line.get(..name.len()).is_some_and(|start| start.eq_ignore_ascii_case(name))
        })?;
        let (kind, value) = rest.strip_prefix(char::is_whitespace)?.trim_start().split_once(char::is_whitespace)?;
        let value = value.trim();
        (kind.starts_with("REG_") && !value.is_empty()).then(|| value.to_owned())
    })
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Convert a CLR COM `CodeBase` value (e.g. `file:///C:/Users/.../ZoteroNextWord.dll`) into a
/// normalized Windows filesystem path string.
pub fn parse_file_uri_windows_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let without_scheme = if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:///"))
    {
        &trimmed[8..]
    } else if trimmed
        .get(..17)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://localhost/"))
    {
        &trimmed[17..]
    } else if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        &trimmed[7..]
    } else {
        trimmed
    };
    percent_decode_utf8(without_scheme).replace('/', "\\")
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_add_in_from_before_the_switch_is_recognised_by_its_file() {
        let dll = std::env::temp_dir().join(format!("zn_word_addin_{}.dll", std::process::id()));
        assert_eq!(dll_follows_ai_switch(&dll), None, "no file");
        let utf16 = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        for (text, follows) in [("mcpEnabled", false), ("x OTHER_AI_APPS_OFF y", true)] {
            std::fs::write(&dll, [b"MZ".to_vec(), utf16(text)].concat()).unwrap();
            assert_eq!(dll_follows_ai_switch(&dll), Some(follows), "{text}");
        }
        let _ = std::fs::remove_file(&dll);
    }

    #[test]
    fn the_registered_file_is_found_in_the_output_of_reg() {
        let output = "\r\nHKEY_CURRENT_USER\\Software\\Classes\\CLSID\\{D2A7E6B4-3C19-4F5E-9A08-71B6C4E2F853}\\InprocServer32\r\n    CodeBase    REG_SZ    file:///C:/Users/Jane%20Doe/AppData/Local/zinc-word-addin/v1/word/addin/ZoteroNextWord.dll\r\n\r\n";
        let codebase = parse_reg_value(output, "CodeBase").expect("the value");
        assert_eq!(
            parse_file_uri_windows_path(&codebase),
            r"C:\Users\Jane Doe\AppData\Local\zinc-word-addin\v1\word\addin\ZoteroNextWord.dll"
        );
        assert_eq!(parse_reg_value(output, "Code"), None);
        assert_eq!(parse_reg_value(output, "Missing"), None);
    }
}
