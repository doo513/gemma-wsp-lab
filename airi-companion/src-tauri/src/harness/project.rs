use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    os::windows::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};
const EXTS: &[&str] = &[
    "rs", "js", "jsx", "mjs", "ts", "tsx", "vue", "py", "md", "txt", "toml", "json", "css", "html",
    "yml", "yaml", "c", "h", "cpp", "go",
];
fn allowed(part: &str) -> bool {
    let part = part.to_ascii_lowercase();
    !part.starts_with('.')
        && !part.ends_with(['.', ' '])
        && !part.contains([':', '*', '?', '<', '>', '|', '"'])
        && ![
            "target",
            "node_modules",
            "dist",
            "vendor",
            "models",
            "credentials",
            "secrets",
        ]
        .contains(&part.as_str())
        && ![
            "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
            "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
        ]
        .contains(&part.split('.').next().unwrap_or(""))
}
fn source(p: &Path) -> bool {
    p.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| EXTS.contains(&s.to_ascii_lowercase().as_str()))
        && p.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
            ![
                "secret",
                "credential",
                "token.json",
                "key.json",
                "auth.json",
                "package-lock",
            ]
            .iter()
            .any(|k| s.to_lowercase().contains(k))
        })
}
pub fn checked(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut path = root.to_owned();
    for c in Path::new(rel).components() {
        let Component::Normal(n) = c else {
            return Err("Use a project-relative source file path".into());
        };
        if !allowed(n.to_str().unwrap_or("")) {
            return Err("Excluded path".into());
        }
        path.push(n);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_attributes() & 0x400 != 0 => {
                return Err("Linked paths are excluded".into())
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => {}
        }
    }
    if !source(&path) || !path.parent().is_some_and(Path::is_dir) {
        return Err("Unsupported source path".into());
    }
    Ok(path)
}
fn load(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(512 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 512 * 1024 || bytes.contains(&0) {
        return Err("File is binary or exceeds 512 KiB".into());
    }
    String::from_utf8(bytes).map_err(|_| "Expected UTF-8 text".into())
}
pub fn read(root: &Path, path: &str, line: usize) -> Result<Value, String> {
    let data = load(&checked(root, path)?)?;
    Ok(
        json!({"path":path,"start":line,"lines":data.lines().skip(line.saturating_sub(1)).take(45).scan(0,|n,s|{*n+=s.len().min(320);(*n<=5500).then(||s.chars().take(320).collect::<String>())}).collect::<Vec<_>>()}),
    )
}
pub fn search(root: &Path, q: &str) -> Result<Value, String> {
    let needle = q.to_lowercase();
    let mut dirs = vec![root.to_owned()];
    let mut hits = vec![];
    let mut visited = 0;
    let mut scanned = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
            visited += 1;
            if visited > 5000 || hits.len() >= 20 || scanned > 20_000_000 {
                return Ok(json!({"matches":hits,"limited":true}));
            }
            if !allowed(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let path = entry.path();
            let Ok(m) = fs::symlink_metadata(&path) else {
                continue;
            };
            if m.file_attributes() & 0x400 != 0 {
                continue;
            }
            if m.is_dir() {
                dirs.push(path);
                continue;
            }
            if !source(&path) || m.len() > 512 * 1024 {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            if rel.to_lowercase().contains(&needle) {
                hits.push(json!({"path":rel}));
            }
            if let Ok(body) = load(&path) {
                scanned += body.len();
                for (i, s) in body.lines().enumerate() {
                    if s.to_lowercase().contains(&needle) {
                        hits.push(json!({"path":rel,"line":i+1,"text":s.chars().take(180).collect::<String>()}));
                        if hits.len() >= 20 {
                            break;
                        }
                    }
                }
            }
        }
    }
    Ok(json!({"matches":hits,"limited":false}))
}

pub struct Edit {
    pub path: String,
    pub old: String,
    pub new: String,
    before: Option<String>,
    after: String,
}
impl Edit {
    pub fn propose(root: &Path, rel: &str, old: &str, new: &str) -> Result<Self, String> {
        let path = checked(root, rel)?;
        let before = if path.exists() {
            Some(load(&path)?)
        } else {
            None
        };
        let crlf = before.as_ref().is_some_and(|s| s.contains("\r\n"));
        let adapt = |snippet: &str| {
            if crlf {
                snippet.replace("\r\n", "\n").replace('\n', "\r\n")
            } else {
                snippet.to_owned()
            }
        };
        let old = adapt(old);
        let new = adapt(new);
        let after = match &before {
            None if old.is_empty() => new.clone(),
            Some(s) if !old.is_empty() && s.matches(&old).count()==1 => s.replacen(&old,&new,1),
            _ => return Err("For an existing file old must uniquely match exact text; for a new file old must be empty".into())
        };
        Ok(Self {
            path: rel.into(),
            old: old.into(),
            new: new.into(),
            before,
            after,
        })
    }
    pub fn apply(&self, root: &Path, id: &str) -> Result<(), String> {
        let path = checked(root, &self.path)?;
        let current = if path.exists() {
            Some(load(&path)?)
        } else {
            None
        };
        if current != self.before {
            return Err("파일이 변경됐습니다. 새 변경안을 요청해 주세요.".into());
        }
        let tmp = path.with_file_name(format!(".airi-edit-{id}.tmp"));
        let mut f = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
        let result = (|| {
            f.write_all(self.after.as_bytes())?;
            f.sync_all()?;
            drop(f);
            if self.before.is_none() {
                fs::hard_link(&tmp, &path)
            } else {
                fs::rename(&tmp, &path)
            }
        })();
        let _ = fs::remove_file(&tmp);
        result.map_err(|e| e.to_string())
    }
}
