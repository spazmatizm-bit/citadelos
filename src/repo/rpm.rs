use crate::config::RepoConfig;
use crate::fetch;
use crate::repo::Package;
use std::fs;
use std::io::Read;
use std::process::Command;

pub fn load_rpm_repo(
    repo: &RepoConfig,
    pb: Option<&indicatif::ProgressBar>,
) -> Result<Vec<Package>, String> {
    let repomd_url = format!("{}/repodata/repomd.xml", repo.url);
    let repomd_path = format!(
        "/tmp/{}_repomd_{}.xml",
        repo.name.replace("/", "_"),
        std::process::id()
    );

    fetch::download_file_with_optional_bar(&repomd_url, &repomd_path, pb)?;

    let content = fs::read_to_string(&repomd_path).map_err(|e| e.to_string())?;

    let primary_href = content
        .split('<')
        .find(|chunk| chunk.contains("primary.xml"))
        .and_then(|chunk| {
            let start = chunk.find("href=\"")? + 6;
            let end = chunk[start..].find('"')? + start;
            Some(chunk[start..end].to_string())
        });

    let href = match primary_href {
        Some(h) => h,
        None => {
            let _ = fs::remove_file(&repomd_path);
            return Err("primary.xml not found in repomd.xml".to_string());
        }
    };

    // Сохраняем с правильным расширением, чтобы понимать чем распаковывать
    let ext = if href.ends_with(".zst") {
        "zst"
    } else if href.ends_with(".xz") {
        "xz"
    } else if href.ends_with(".gz") {
        "gz"
    } else {
        "xml"
    };

    let primary_url = format!("{}/{}", repo.url, href);
    let primary_path = format!(
        "/tmp/{}_primary_{}.{}",
        repo.name.replace("/", "_"),
        std::process::id(),
        ext
    );

    fetch::download_file_with_optional_bar(&primary_url, &primary_path, pb)?;

    let xml_content = match ext {
        "zst" => {
            let output = Command::new("zstd")
                .args(["-d", "-c", &primary_path])
                .output()
                .map_err(|e| format!("zstd: {}", e))?;
            if !output.status.success() {
                return Err("zstd decompress failed".to_string());
            }
            String::from_utf8_lossy(&output.stdout).to_string()
        }
        "xz" => {
            let output = Command::new("xz")
                .args(["-d", "-c", &primary_path])
                .output()
                .map_err(|e| format!("xz: {}", e))?;
            if !output.status.success() {
                return Err("xz decompress failed".to_string());
            }
            String::from_utf8_lossy(&output.stdout).to_string()
        }
        "gz" => {
            let file = fs::File::open(&primary_path).map_err(|e| e.to_string())?;
            let mut gz = flate2::read::GzDecoder::new(file);
            let mut s = String::new();
            gz.read_to_string(&mut s).map_err(|e| e.to_string())?;
            s
        }
        _ => fs::read_to_string(&primary_path).map_err(|e| e.to_string())?,
    };

    let packages = parse_primary_xml(&xml_content, &repo.name)?;

    let _ = fs::remove_file(&repomd_path);
    let _ = fs::remove_file(&primary_path);

    Ok(packages)
}

fn parse_primary_xml(xml: &str, repo_name: &str) -> Result<Vec<Package>, String> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut packages = Vec::new();

    let mut cur_name = String::new();
    let mut cur_ver = String::new();
    let mut cur_href = String::new();
    let mut cur_size: Option<u64> = None;
    let mut cur_license: Option<String> = None;
    let mut cur_deps: Vec<String> = Vec::new();
    let mut cur_sha256: Option<String> = None;
    let mut cur_checksum_type: Option<String> = None;

    let mut in_package = false;
    let mut in_version = false;
    let mut in_location = false;
    let mut in_size = false;
    let mut in_license = false;
    let mut in_checksum = false;
    let mut in_entry_name = false; // <rpm:entry name="..."/>
    let mut in_requires = false; // inside <rpm:requires>, not provides/obsoletes

    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.local_name();
                let name = local.as_ref();
                match name {
                    b"package" => {
                        in_package = true;
                        cur_name.clear();
                        cur_ver.clear();
                        cur_href.clear();
                        cur_size = None;
                        cur_license = None;
                        cur_deps.clear();
                        cur_sha256 = None;
                        cur_checksum_type = None;
                        in_requires = false;
                    }
                    b"version" => in_version = true,
                    b"location" => in_location = true,
                    b"size" => in_size = true,
                    b"license" => in_license = true,
                    b"checksum" => {
                        in_checksum = true;
                        cur_checksum_type = attr(&e, b"type");
                    }
                    b"entry" => in_entry_name = true,
                    b"requires" => in_requires = true,
                    b"name" if in_package => {
                        // <name> внутри <package>, но также внутри <rpm:entry>.
                        // entry обрабатываем отдельно, тут только package name
                    }
                    _ => {}
                }

                if in_version {
                    if let Some(v) = attr(&e, b"ver") {
                        cur_ver = v;
                    }
                }
                if in_location {
                    if let Some(v) = attr(&e, b"href") {
                        cur_href = v;
                    }
                }
                if in_size {
                    if let Some(v) = attr(&e, b"package") {
                        cur_size = v.parse::<u64>().ok();
                    }
                }
                if in_entry_name && in_requires {
                    if let Some(v) = attr(&e, b"name") {
                        let dep = v
                            .split(['>', '<', '=', ' '])
                            .next()
                            .unwrap_or(&v)
                            .to_string();
                        let clean = dep.trim().to_string();
                        if is_real_pkg_name(&clean) && !cur_deps.contains(&clean) {
                            cur_deps.push(clean);
                        }
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let local = e.local_name();
                let name = local.as_ref();
                match name {
                    b"version" => {
                        if let Some(v) = attr(&e, b"ver") {
                            cur_ver = v;
                        }
                    }
                    b"location" => {
                        if let Some(v) = attr(&e, b"href") {
                            cur_href = v;
                        }
                    }
                    b"size" => {
                        if let Some(v) = attr(&e, b"package") {
                            cur_size = v.parse::<u64>().ok();
                        }
                    }
                    b"entry" if in_requires => {
                        if let Some(v) = attr(&e, b"name") {
                            let dep = v
                                .split(['>', '<', '=', ' '])
                                .next()
                                .unwrap_or(&v)
                                .trim()
                                .to_string();
                            if is_real_pkg_name(&dep) && !cur_deps.contains(&dep) {
                                cur_deps.push(dep);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(t)) => {
                if in_license {
                    let s = t.unescape().unwrap_or_default().to_string();
                    if !s.trim().is_empty() {
                        cur_license = Some(s.trim().to_string());
                    }
                }
                if in_checksum {
                    let s = t.unescape().unwrap_or_default().to_string();
                    let is_sha256 = cur_checksum_type
                        .as_deref()
                        .map(|kind| kind.eq_ignore_ascii_case("sha256"))
                        .unwrap_or(true);
                    if is_sha256 && !s.trim().is_empty() {
                        cur_sha256 = Some(s.trim().to_ascii_lowercase());
                    }
                }
                if in_package && !in_version && cur_name.is_empty() {
                    // <name>text</name> в <package>
                    // (в Fedora primary.xml это есть)
                    let s = t.unescape().unwrap_or_default().to_string();
                    if !s.trim().is_empty() && cur_name.is_empty() {
                        cur_name = s.trim().to_string();
                    }
                }
            }
            Ok(Event::End(e)) => {
                let local = e.local_name();
                let name = local.as_ref();
                match name {
                    b"package" => {
                        if !cur_name.is_empty() && !cur_ver.is_empty() {
                            let size = cur_size.map(format_size);
                            packages.push(Package {
                                name: cur_name.clone(),
                                version: cur_ver.clone(),
                                repo: repo_name.to_string(),
                                size,
                                license: cur_license.clone(),
                                dependencies: cur_deps.clone(),
                                provides: Vec::new(),
                                filename: if cur_href.is_empty() {
                                    None
                                } else {
                                    Some(cur_href.clone())
                                },
                                sha256: cur_sha256.clone(),
                                groups: Vec::new(),
                                conflicts: Vec::new(),
                            });
                        }
                        in_package = false;
                    }
                    b"version" => in_version = false,
                    b"location" => in_location = false,
                    b"size" => in_size = false,
                    b"license" => in_license = false,
                    b"checksum" => {
                        in_checksum = false;
                        cur_checksum_type = None;
                    }
                    b"entry" => in_entry_name = false,
                    b"requires" => in_requires = false,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML parse error: {}", e)),
            _ => {}
        }
        buf.clear();
    }

    Ok(packages)
}

fn attr(e: &quick_xml::events::BytesStart, key: &[u8]) -> Option<String> {
    for a in e.attributes() {
        let a = match a {
            Ok(a) => a,
            Err(_) => continue,
        };
        if a.key.local_name().as_ref() == key {
            return String::from_utf8(a.value.to_vec()).ok();
        }
    }
    None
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

/// Отсеивает RPM requires вида "libc.so.6()(64bit)", "rtld(GNU_HASH)",
/// "fastfetch(x86-64)" и оставляет только чистые имена пакетов.
fn is_real_pkg_name(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    // отбрасываем всё, что содержит скобки, .so, rtld(, config(
    if s.contains('(') || s.contains(')') {
        return false;
    }
    if s.contains(".so") {
        return false;
    }
    // отбрасываем provides/требования с версиями внутри имени
    if s.contains('>') || s.contains('<') || s.contains('=') {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_keeps_real_requires_only() {
        let xml = r#"<?xml version="1.0"?>
<metadata xmlns="http://linux.duke.edu/metadata/common"
          xmlns:rpm="http://linux.duke.edu/metadata/rpm">
  <package type="rpm">
    <name>hello</name>
    <arch>x86_64</arch>
    <version epoch="0" ver="2.12.1" rel="5.fc43"/>
    <checksum type="sha256">abc</checksum>
    <size package="70000" installed="200000"/>
    <location href="Packages/h/hello-2.12.1-5.fc43.x86_64.rpm"/>
    <format>
      <rpm:license>GPLv3+</rpm:license>
      <rpm:provides>
        <rpm:entry name="hello" flags="EQ" epoch="0" ver="2.12.1"/>
        <rpm:entry name="hello(x86-64)"/>
      </rpm:provides>
      <rpm:requires>
        <rpm:entry name="libc.so.6()(64bit)"/>
        <rpm:entry name="rtld(GNU_HASH)"/>
        <rpm:entry name="glibc" flags="GE" epoch="0" ver="2.38"/>
        <rpm:entry name="info"/>
      </rpm:requires>
    </format>
  </package>
</metadata>"#;

        let packages = parse_primary_xml(xml, "fedora/43").unwrap();
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "hello");
        assert_eq!(packages[0].version, "2.12.1");
        assert_eq!(packages[0].dependencies, vec!["glibc", "info"]);
        assert_eq!(packages[0].license.as_deref(), Some("GPLv3+"));
    }
}
