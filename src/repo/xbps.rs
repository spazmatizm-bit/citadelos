use crate::config::RepoConfig;
use crate::fetch;
use crate::repo::Package;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::fs;
use std::io::Read;

pub fn load_xbps_repo(
    repo: &RepoConfig,
    pb: Option<&indicatif::ProgressBar>,
) -> Result<Vec<Package>, String> {
    // Void publishes `index.plist` directly on old mirrors and an
    // `<arch>-repodata` tarball on current ones. Try the plain index first so
    // existing mirrors keep working, then fall back to the repodata bundle.
    let arch = crate::compat::tools::native_arch();
    let candidates = [
        format!("{}/index.plist", repo.url),
        format!("{}/{}-repodata", repo.url, arch),
    ];

    let mut last_error = None;
    for url in candidates {
        let path = format!(
            "/tmp/{}_index_{}.plist",
            repo.name.replace("/", "_"),
            std::process::id()
        );
        match fetch::download_file_with_optional_bar(&url, &path, pb) {
            Ok(()) => {
                let bytes = fs::read(&path).map_err(|e| e.to_string())?;
                let _ = fs::remove_file(&path);
                let content = decode_index(&bytes)?;
                return Ok(parse_index_plist(&content, &repo.name));
            }
            Err(error) => last_error = Some(error),
        }
    }

    Err(last_error.unwrap_or_else(|| "no XBPS index available".to_string()))
}

/// XBPS repodata is a zstd-compressed tarball holding `index.plist`. Older
/// mirrors serve the plist (sometimes gzipped) directly.
fn decode_index(bytes: &[u8]) -> Result<String, String> {
    let decoded = if bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        zstd::stream::decode_all(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?
    } else if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
        out
    } else {
        bytes.to_vec()
    };

    if let Some(text) = tar_index(&decoded) {
        return Ok(text);
    }
    String::from_utf8(decoded).map_err(|e| e.to_string())
}

fn tar_index(data: &[u8]) -> Option<String> {
    let mut archive = tar::Archive::new(std::io::Cursor::new(data));
    let entries = archive.entries().ok()?;
    for mut entry in entries.flatten() {
        let path = match entry.path() {
            Ok(path) => path.to_string_lossy().to_string(),
            Err(_) => continue,
        };
        if path == "index.plist" || path.ends_with("/index.plist") {
            let mut text = String::new();
            if entry.read_to_string(&mut text).is_ok() {
                return Some(text);
            }
        }
    }
    None
}

// ─────────────────────────────────────────────────────────────────────────────
// Property list parsing
// ─────────────────────────────────────────────────────────────────────────────

enum PlistValue {
    Dict(Vec<(String, PlistValue)>),
    Array(Vec<PlistValue>),
    Scalar(String),
    /// Boolean values are parsed for completeness but repodata does not use
    /// them; the payload is kept so the parser remains a faithful plist reader.
    #[allow(dead_code)]
    Bool(bool),
}

fn parse_plist(xml: &str) -> Result<PlistValue, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(event) => match event.name().as_ref() {
                b"plist" => continue,
                _ => return parse_started(&mut reader, &event),
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Err("empty property list".to_string())
}

fn parse_started<'a>(
    reader: &mut Reader<&'a [u8]>,
    event: &BytesStart<'a>,
) -> Result<PlistValue, String> {
    let name = event.name();
    match name.as_ref() {
        b"dict" => parse_dict(reader),
        b"array" => parse_array(reader),
        b"true" => Ok(PlistValue::Bool(true)),
        b"false" => Ok(PlistValue::Bool(false)),
        _ => {
            let text = reader.read_text(name).map_err(|e| e.to_string())?;
            Ok(PlistValue::Scalar(unescape_text(&text)?))
        }
    }
}

fn unescape_text(raw: &str) -> Result<String, String> {
    quick_xml::escape::unescape(raw)
        .map(|text| text.into_owned())
        .map_err(|e| e.to_string())
}

fn parse_next_value(reader: &mut Reader<&[u8]>) -> Result<PlistValue, String> {
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(event) => return parse_started(reader, &event),
            Event::Empty(event) => {
                return match event.name().as_ref() {
                    b"true" => Ok(PlistValue::Bool(true)),
                    b"false" => Ok(PlistValue::Bool(false)),
                    b"dict" => Ok(PlistValue::Dict(Vec::new())),
                    b"array" => Ok(PlistValue::Array(Vec::new())),
                    _ => Ok(PlistValue::Scalar(String::new())),
                }
            }
            Event::End(_) => return Err("unexpected end of element".to_string()),
            Event::Eof => return Err("unexpected end of property list".to_string()),
            _ => {}
        }
    }
}

fn parse_dict(reader: &mut Reader<&[u8]>) -> Result<PlistValue, String> {
    let mut entries = Vec::new();
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(event) => {
                if event.name().as_ref() == b"key" {
                    let key = reader.read_text(event.name()).map_err(|e| e.to_string())?;
                    let key = unescape_text(&key)?;
                    let value = parse_next_value(reader)?;
                    entries.push((key, value));
                } else {
                    // Unknown wrapper element: parse and discard it.
                    let _ = parse_started(reader, &event)?;
                }
            }
            Event::End(event) if event.name().as_ref() == b"dict" => {
                return Ok(PlistValue::Dict(entries));
            }
            Event::Eof => return Err("unterminated dictionary".to_string()),
            _ => {}
        }
    }
}

fn parse_array(reader: &mut Reader<&[u8]>) -> Result<PlistValue, String> {
    let mut values = Vec::new();
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(event) => values.push(parse_started(reader, &event)?),
            Event::Empty(event) => values.push(match event.name().as_ref() {
                b"true" => PlistValue::Bool(true),
                b"false" => PlistValue::Bool(false),
                _ => PlistValue::Scalar(String::new()),
            }),
            Event::End(event) if event.name().as_ref() == b"array" => {
                return Ok(PlistValue::Array(values));
            }
            Event::Eof => return Err("unterminated array".to_string()),
            _ => {}
        }
    }
}

fn dict_get<'a>(entries: &'a [(String, PlistValue)], key: &str) -> Option<&'a PlistValue> {
    entries
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn dict_scalar<'a>(entries: &'a [(String, PlistValue)], key: &str) -> Option<&'a str> {
    match dict_get(entries, key) {
        Some(PlistValue::Scalar(value)) => Some(value),
        _ => None,
    }
}

fn dict_array(entries: &[(String, PlistValue)], key: &str) -> Vec<String> {
    match dict_get(entries, key) {
        Some(PlistValue::Array(values)) => values
            .iter()
            .filter_map(|value| match value {
                PlistValue::Scalar(value) => Some(value.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_index_plist(content: &str, repo_name: &str) -> Vec<Package> {
    if content.contains("<plist") {
        return parse_xml_index(content, repo_name);
    }
    parse_legacy_index(content, repo_name)
}

fn parse_xml_index(content: &str, repo_name: &str) -> Vec<Package> {
    let Ok(PlistValue::Dict(entries)) = parse_plist(content) else {
        return Vec::new();
    };

    let mut packages = Vec::new();
    for (name, value) in entries {
        let PlistValue::Dict(fields) = value else {
            continue;
        };
        let pkgver = dict_scalar(&fields, "pkgver").unwrap_or(&name);
        let (pkg_name, version) = match split_pkgname(pkgver) {
            Some(split) => split,
            None => (name.clone(), pkgver.to_string()),
        };
        let arch = dict_scalar(&fields, "architecture")
            .filter(|arch| !arch.is_empty())
            .unwrap_or_else(|| crate::compat::tools::native_arch());

        let dependencies = dict_array(&fields, "run_depends")
            .iter()
            .filter_map(|dep| dependency_name(dep))
            .collect();

        let size = dict_scalar(&fields, "installed_size")
            .or_else(|| dict_scalar(&fields, "filename-size"))
            .and_then(|size| size.parse::<u64>().ok())
            .map(format_size);

        packages.push(Package {
            name: pkg_name,
            version,
            repo: repo_name.to_string(),
            size,
            license: dict_scalar(&fields, "license").map(str::to_string),
            dependencies,
            provides: dict_array(&fields, "provides")
                .iter()
                .filter_map(|dep| dependency_name(dep))
                .collect(),
            filename: Some(format!("{}.{}.xbps", pkgver, arch)),
            sha256: dict_scalar(&fields, "filename-sha256").map(str::to_string),
            groups: Vec::new(),
            conflicts: Vec::new(),
        });
    }
    packages
}

/// Old XBPS indexes used one `key value` pair per line.
fn parse_legacy_index(content: &str, repo_name: &str) -> Vec<Package> {
    let mut packages = Vec::new();
    let mut cur = Package {
        name: String::new(),
        version: String::new(),
        repo: repo_name.to_string(),
        size: None,
        license: None,
        dependencies: Vec::new(),
        provides: Vec::new(),
        filename: None,
        sha256: None,
        groups: Vec::new(),
        conflicts: Vec::new(),
    };
    let mut in_block = false;

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "{" {
            in_block = true;
            cur = Package {
                name: String::new(),
                version: String::new(),
                repo: repo_name.to_string(),
                size: None,
                license: None,
                dependencies: Vec::new(),
                provides: Vec::new(),
                filename: None,
                sha256: None,
                groups: Vec::new(),
                conflicts: Vec::new(),
            };
            continue;
        }
        if line == "}" {
            if in_block && !cur.name.is_empty() && !cur.version.is_empty() {
                packages.push(cur.clone());
            }
            in_block = false;
            continue;
        }
        if !in_block {
            continue;
        }
        let (key, value) = match line.split_once(' ') {
            Some(kv) => kv,
            None => continue,
        };
        match key {
            "pkgname" => {
                if let Some((name, ver)) = split_pkgname(value) {
                    cur.name = name;
                    cur.version = ver;
                } else {
                    cur.name = value.to_string();
                }
            }
            "filename" => cur.filename = Some(value.to_string()),
            "license" => cur.license = Some(value.to_string()),
            "run_depends" | "depends" => {
                for dep in value.split_whitespace() {
                    if let Some(name) = dependency_name(dep) {
                        cur.dependencies.push(name);
                    }
                }
            }
            "installed_size" => {
                if let Ok(size) = value.parse::<u64>() {
                    cur.size = Some(format_size(size));
                }
            }
            _ => {}
        }
    }
    packages
}

fn dependency_name(dep: &str) -> Option<String> {
    let name = dep.split(['>', '<', '=']).next().unwrap_or(dep).trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn split_pkgname(s: &str) -> Option<(String, String)> {
    let (rest, rev) = s.rsplit_once('_')?;
    let mut split_at = None;
    for (i, c) in rest.char_indices() {
        if c == '-' {
            if let Some(next) = rest[i + 1..].chars().next() {
                if next.is_ascii_digit() {
                    split_at = Some(i);
                }
            }
        }
    }
    let idx = split_at?;
    let name = rest[..idx].to_string();
    let version = format!("{}_{}", &rest[idx + 1..], rev);
    Some((name, version))
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / 1024.0 / 1024.0 / 1024.0)
    } else if bytes >= 1024 * 1024 {
        format!("{:.2} MiB", bytes as f64 / 1024.0 / 1024.0)
    } else if bytes >= 1024 {
        format!("{:.2} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_void_repodata_plist() {
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>bash</key>
    <dict>
        <key>architecture</key>
        <string>x86_64</string>
        <key>filename-sha256</key>
        <string>abc123</string>
        <key>installed_size</key>
        <integer>12000000</integer>
        <key>license</key>
        <string>GPL-3.0-or-later</string>
        <key>pkgver</key>
        <string>bash-5.2.037_1</string>
        <key>run_depends</key>
        <array>
            <string>readline&gt;=8.0_1</string>
            <string>glibc&gt;=2.38_1</string>
        </array>
    </dict>
    <key>noarch-pkg</key>
    <dict>
        <key>architecture</key>
        <string>noarch</string>
        <key>pkgver</key>
        <string>noarch-pkg-1.0_1</string>
    </dict>
</dict>
</plist>"#;
        let packages = parse_index_plist(plist, "void/current");
        assert_eq!(packages.len(), 2);

        let bash = packages.iter().find(|pkg| pkg.name == "bash").unwrap();
        assert_eq!(bash.version, "5.2.037_1");
        assert_eq!(bash.dependencies, vec!["readline", "glibc"]);
        assert_eq!(bash.filename.as_deref(), Some("bash-5.2.037_1.x86_64.xbps"));
        assert_eq!(bash.sha256.as_deref(), Some("abc123"));
        assert_eq!(bash.license.as_deref(), Some("GPL-3.0-or-later"));
        assert_eq!(bash.size.as_deref(), Some("11.44 MiB"));

        let noarch = packages
            .iter()
            .find(|pkg| pkg.name == "noarch-pkg")
            .unwrap();
        assert_eq!(
            noarch.filename.as_deref(),
            Some("noarch-pkg-1.0_1.noarch.xbps")
        );
    }

    #[test]
    fn decodes_zstd_repodata_tarball() {
        let plist = r#"<plist version="1.0"><dict><key>foo</key><dict><key>pkgver</key><string>foo-1.0_1</string><key>architecture</key><string>x86_64</string></dict></dict></plist>"#;
        let mut tar = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar);
            let mut header = tar::Header::new_gnu();
            header.set_size(plist.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "index.plist", plist.as_bytes())
                .unwrap();
            builder.finish().unwrap();
        }
        let compressed = zstd::stream::encode_all(std::io::Cursor::new(&tar), 3).unwrap();
        let text = decode_index(&compressed).unwrap();
        assert!(text.contains("foo-1.0_1"));
    }
}
