//! Thin client for the Teetsh web-app API (https://api.teetsh.com/v0).

use std::{
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Datelike, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use regex::Regex;
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub struct Classroom {
    pub id: String,
    pub name: String,
    pub degree: Option<String>,
}

/// In Teetsh a class is internally called a "school".
#[derive(Debug, Clone)]
pub struct ClassInfo {
    pub school_id: String,
    pub name: String,
    pub schoolyear_id: String,
    pub schoolyear_label: String,
    pub year: i64,
    pub classrooms: Vec<Classroom>,
}

impl ClassInfo {
    pub fn path(&self) -> String {
        format!(
            "/schoolyears/{}/schools/{}",
            self.schoolyear_id, self.school_id
        )
    }
}

pub struct Teetsh {
    http: reqwest::Client,
    api: String,
    token_file: PathBuf,
    token: Mutex<Option<String>>,
    classes: Mutex<Option<(Instant, Vec<ClassInfo>)>>,
    pub tz: Tz,
    read_only: bool,
    write_schools: Vec<String>,
    default_class: Option<String>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn default_token_file() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("teetsh-mcp").join("token")
}

impl Teetsh {
    pub fn from_env() -> Result<Self> {
        let tz: Tz = env("TEETSH_TIMEZONE")
            .unwrap_or_else(|| "Europe/Paris".into())
            .parse()
            .map_err(|e| anyhow!("invalid TEETSH_TIMEZONE: {e}"))?;
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .user_agent(concat!("teetsh-mcp/", env!("CARGO_PKG_VERSION")))
                .build()?,
            api: env("TEETSH_API_URL").unwrap_or_else(|| "https://api.teetsh.com/v0".into()),
            token_file: env("TEETSH_TOKEN_FILE")
                .map(PathBuf::from)
                .unwrap_or_else(default_token_file),
            token: Mutex::new(None),
            classes: Mutex::new(None),
            tz,
            read_only: env("TEETSH_READ_ONLY")
                .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            write_schools: env("TEETSH_WRITE_SCHOOLS")
                .map(|v| {
                    v.split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            default_class: env("TEETSH_DEFAULT_CLASS"),
        })
    }

    pub fn guard_info(&self) -> Value {
        json!({ "read_only": self.read_only, "write_schools": self.write_schools })
    }

    // ------------------------------------------------------------------ auth

    fn read_token_source(&self) -> Option<String> {
        if let Some(t) = env("TEETSH_TOKEN") {
            return Some(t);
        }
        std::fs::read_to_string(&self.token_file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn save_token(&self, token: &str) {
        if let Some(dir) = self.token_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&self.token_file, token).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &self.token_file,
                    std::fs::Permissions::from_mode(0o600),
                );
            }
        }
    }

    async fn login(&self) -> Result<Option<String>> {
        let (Some(email), Some(password)) = (env("TEETSH_EMAIL"), env("TEETSH_PASSWORD")) else {
            return Ok(None);
        };
        let form = reqwest::multipart::Form::new()
            .text("email", email)
            .text("password", password);
        let res = self
            .http
            .post(format!("{}/login", self.api))
            .multipart(form)
            .send()
            .await?;
        if !res.status().is_success() {
            bail!("Teetsh login failed ({})", res.status());
        }
        let v: Value = res.json().await?;
        let token = v["token"]
            .as_str()
            .context("Teetsh login returned no token")?
            .to_string();
        self.save_token(&token);
        Ok(Some(token))
    }

    async fn current_token(&self) -> Result<String> {
        let mut guard = self.token.lock().await;
        if guard.is_none() {
            *guard = match self.read_token_source() {
                Some(t) => Some(t),
                None => self.login().await?,
            };
        }
        guard.clone().ok_or_else(|| {
            anyhow!(
                "No Teetsh token. On app.teetsh.com run `copy(localStorage.getItem('id_token'))` in the DevTools console and save it to {} (or set TEETSH_EMAIL / TEETSH_PASSWORD).",
                self.token_file.display()
            )
        })
    }

    // --------------------------------------------------------------- request

    pub async fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        self.request_inner(method, path, body, false).await
    }

    async fn request_inner(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        retried: bool,
    ) -> Result<Value> {
        let token = self.current_token().await?;
        let url = if path.starts_with("http") {
            path.to_string()
        } else if path.starts_with('/') {
            format!("{}{}", self.api, path)
        } else {
            format!("{}/{}", self.api, path)
        };
        let m = Method::from_bytes(method.to_uppercase().as_bytes())?;
        let mut req = self
            .http
            .request(m, &url)
            .bearer_auth(&token)
            .header("Accept", "application/json");
        if let Some(b) = &body {
            req = req.json(b);
        }
        let res = req
            .send()
            .await
            .with_context(|| format!("network error calling {path}"))?;
        let status = res.status();

        // The API rotates the session token through this header.
        if let Some(rotated) = res
            .headers()
            .get("x-teetsh-token")
            .and_then(|v| v.to_str().ok())
            && !rotated.is_empty()
            && rotated != token
        {
            *self.token.lock().await = Some(rotated.to_string());
            self.save_token(rotated);
        }

        let text = res.text().await.unwrap_or_default();
        let data: Value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };

        if status.as_u16() == 401 && !retried {
            // The user may have saved a fresh token, or we can log in.
            if let Some(fresh) = self.read_token_source().filter(|t| *t != token) {
                *self.token.lock().await = Some(fresh);
                return Box::pin(self.request_inner(method, path, body, true)).await;
            }
            if let Ok(Some(t)) = self.login().await {
                *self.token.lock().await = Some(t);
                return Box::pin(self.request_inner(method, path, body, true)).await;
            }
        }

        if !status.is_success() {
            let title = data["errors"][0]["title"]
                .as_str()
                .map(str::to_string)
                .or_else(|| data.as_str().map(str::to_string))
                .unwrap_or_else(|| status.to_string());
            let hint = if status.as_u16() == 401 {
                format!(
                    " — your Teetsh session expired. Re-copy localStorage 'id_token' from app.teetsh.com into {}",
                    self.token_file.display()
                )
            } else {
                String::new()
            };
            bail!(
                "Teetsh API {} {} → {}: {}{}",
                method.to_uppercase(),
                path,
                status.as_u16(),
                title,
                hint
            );
        }
        Ok(data)
    }

    // --------------------------------------------------------------- classes

    pub async fn list_classes(&self, force: bool) -> Result<Vec<ClassInfo>> {
        {
            let cache = self.classes.lock().await;
            if let Some((at, list)) = cache.as_ref()
                && !force
                && at.elapsed() < Duration::from_secs(300)
            {
                return Ok(list.clone());
            }
        }
        let res = self
            .request("GET", "/schoolyears?include=classrooms", None)
            .await?;
        let mut list = Vec::new();
        for y in res["data"].as_array().into_iter().flatten() {
            for s in y["schools"].as_array().into_iter().flatten() {
                list.push(ClassInfo {
                    school_id: str_of(&s["id"]),
                    name: str_of(&s["name"]),
                    schoolyear_id: str_of(&y["id"]),
                    schoolyear_label: str_of(&y["label"]),
                    year: y["year"].as_i64().unwrap_or(0),
                    classrooms: s["classrooms"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|c| Classroom {
                            id: str_of(&c["id"]),
                            name: str_of(&c["name"]),
                            degree: c["degree"].as_str().map(str::to_string),
                        })
                        .collect(),
                });
            }
        }
        list.sort_by_key(|c| std::cmp::Reverse(c.year));
        *self.classes.lock().await = Some((Instant::now(), list.clone()));
        Ok(list)
    }

    /// Resolve a class by id or case-insensitive name (most recent school year wins).
    pub async fn resolve_class(&self, r: Option<&str>) -> Result<ClassInfo> {
        let list = self.list_classes(false).await?;
        let known = || {
            list.iter()
                .map(|c| format!("\"{}\" ({})", c.name, c.schoolyear_label))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let wanted = r
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.default_class.clone());
        let Some(wanted) = wanted else {
            let latest = list.first().map(|c| c.year);
            let current: Vec<_> = list.iter().filter(|c| Some(c.year) == latest).collect();
            if current.len() == 1 {
                return Ok(current[0].clone());
            }
            bail!(
                "Several classes exist; pass \"classe\" (one of: {}).",
                known()
            );
        };
        list.iter()
            .find(|c| c.school_id == wanted)
            .or_else(|| {
                list.iter()
                    .find(|c| c.name.to_lowercase() == wanted.to_lowercase())
            })
            .cloned()
            .ok_or_else(|| anyhow!("Unknown classe \"{wanted}\". Known: {}", known()))
    }

    // ----------------------------------------------------------------- guard

    pub fn assert_can_write_class(&self, c: &ClassInfo) -> Result<()> {
        if self.read_only {
            bail!("Write refused: TEETSH_READ_ONLY is enabled.");
        }
        if !self.write_schools.is_empty()
            && !self
                .write_schools
                .iter()
                .any(|w| *w == c.school_id || w.to_lowercase() == c.name.to_lowercase())
        {
            bail!(
                "Write refused: classe \"{}\" is not in TEETSH_WRITE_SCHOOLS ({}).",
                c.name,
                self.write_schools.join(", ")
            );
        }
        Ok(())
    }

    pub fn assert_can_write_user(&self) -> Result<()> {
        if self.read_only {
            bail!("Write refused: TEETSH_READ_ONLY is enabled.");
        }
        Ok(())
    }

    pub async fn assert_can_write_path(&self, path: &str) -> Result<()> {
        self.assert_can_write_user()?;
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"(?i)/schools/([0-9a-f-]{36})").unwrap());
        if let Some(m) = re.captures(path) {
            let c = self
                .resolve_class(Some(&m[1]))
                .await
                .map_err(|_| anyhow!("Write refused: unknown class id {}.", &m[1]))?;
            self.assert_can_write_class(&c)?;
        }
        Ok(())
    }

    // ----------------------------------------------------------------- dates

    /// "2026-12-01T08:30" (local) or full RFC 3339 → UTC instant + local offset in minutes.
    pub fn local_to_utc(&self, input: &str) -> Result<(DateTime<Utc>, i32)> {
        let utc = if let Ok(d) = DateTime::parse_from_rfc3339(input) {
            d.with_timezone(&Utc)
        } else {
            let s = input.trim().replace(' ', "T");
            let naive = NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M")
                .or_else(|_| NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S"))
                .map_err(|_| {
                    anyhow!("Invalid local datetime \"{input}\" (expected YYYY-MM-DDTHH:MM)")
                })?;
            self.tz
                .from_local_datetime(&naive)
                .earliest()
                .ok_or_else(|| anyhow!("Invalid local time {input} (DST gap)"))?
                .with_timezone(&Utc)
        };
        Ok((utc, self.offset_min(&utc)))
    }

    pub fn offset_min(&self, utc: &DateTime<Utc>) -> i32 {
        let local = utc.with_timezone(&self.tz);
        (local.naive_local() - utc.naive_utc()).num_minutes() as i32
    }

    /// UTC ISO string → (YYYY-MM-DD, HH:MM, french weekday) in local time.
    pub fn utc_to_local(&self, iso: &str) -> (String, String, String) {
        let Ok(d) = DateTime::parse_from_rfc3339(iso) else {
            return (iso.to_string(), String::new(), String::new());
        };
        self.local_parts(&d.with_timezone(&Utc))
    }

    pub fn local_parts(&self, utc: &DateTime<Utc>) -> (String, String, String) {
        const DAYS: [&str; 7] = [
            "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche",
        ];
        let l = utc.with_timezone(&self.tz);
        (
            l.format("%Y-%m-%d").to_string(),
            l.format("%H:%M").to_string(),
            DAYS[l.weekday().num_days_from_monday() as usize].to_string(),
        )
    }
}

pub fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

// --------------------------------------------------------------------- HTML

pub fn html_to_text(html: &str) -> String {
    static RES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            (r"(?i)<br\s*/?>", "\n"),
            (r"(?i)</?(strong|b)(\s[^>]*)?>", "**"),
            (r"(?i)</?(em|i)(\s[^>]*)?>", "*"),
            (r"(?i)</?u(\s[^>]*)?>", "__"),
            (r"(?i)</?(s|strike|del)(\s[^>]*)?>", "~~"),
            (r"(?i)<li[^>]*>", "\n- "),
            (r"(?i)</li>", ""),
            (r"(?i)</(p|div|h[1-6]|ul|ol|tr)>", "\n"),
            (r"<[^>]+>", ""),
        ]
        .into_iter()
        .map(|(p, r)| (Regex::new(p).unwrap(), r))
        .collect()
    });
    let mut s = html.to_string();
    for (re, rep) in res {
        s = re.replace_all(&s, *rep).into_owned();
    }
    s = s
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    static WS: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (trail, many) = WS.get_or_init(|| {
        (
            Regex::new(r"[ \t]+\n").unwrap(),
            Regex::new(r"\n{3,}").unwrap(),
        )
    });
    let s = trail.replace_all(&s, "\n");
    many.replace_all(&s, "\n\n").trim().to_string()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Escape a line of plain text (unless it may hold inline HTML tags) and turn
/// **gras**, *italique*, __souligné__, ~~barré~~ into HTML.
fn inline_html(s: &str, raw: bool) -> String {
    static RES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            (r"\*\*([^*\n]+?)\*\*", "<strong>$1</strong>"),
            (r"__([^_\n]+?)__", "<u>$1</u>"),
            (r"~~([^~\n]+?)~~", "<s>$1</s>"),
            (r"\*([^*\s][^*\n]*?)\*", "<em>$1</em>"),
        ]
        .into_iter()
        .map(|(p, r)| (Regex::new(p).unwrap(), r))
        .collect()
    });
    let mut out = if raw { s.to_string() } else { escape_html(s) };
    for (re, rep) in res {
        out = re.replace_all(&out, *rep).into_owned();
    }
    out
}

/// Block-level HTML is kept as-is; plain text (optionally with inline tags such as
/// <span style>) becomes paragraphs and "- " bullet lists.
pub fn text_to_html(input: &str) -> String {
    static IS_HTML: OnceLock<Regex> = OnceLock::new();
    static HAS_TAG: OnceLock<Regex> = OnceLock::new();
    static BULLET: OnceLock<Regex> = OnceLock::new();
    if input.is_empty() {
        return String::new();
    }
    if IS_HTML
        .get_or_init(|| {
            Regex::new(r"(?i)</?(p|div|ul|ol|li|h[1-6]|table|tr|td|th|br|blockquote|hr)\b[^>]*>")
                .unwrap()
        })
        .is_match(input)
    {
        return input.to_string();
    }
    let raw = HAS_TAG
        .get_or_init(|| Regex::new(r"(?i)</?[a-z][^>]*>").unwrap())
        .is_match(input);
    let bullet = BULLET.get_or_init(|| Regex::new(r"^\s*[-*•]\s+").unwrap());
    let normalized = input.replace('\r', "");
    let blocks = Regex::new(r"\n{2,}").unwrap();
    blocks
        .split(&normalized)
        .map(|b| {
            let lines: Vec<&str> = b.split('\n').collect();
            if lines.iter().all(|l| bullet.is_match(l)) {
                let items: String = lines
                    .iter()
                    .map(|l| format!("<li>{}</li>", inline_html(&bullet.replace(l, ""), raw)))
                    .collect();
                format!("<ul>{items}</ul>")
            } else {
                format!(
                    "<p>{}</p>",
                    lines
                        .iter()
                        .map(|l| inline_html(l, raw))
                        .collect::<Vec<_>>()
                        .join("<br>")
                )
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_roundtrip() {
        assert_eq!(
            text_to_html("a\nb\n\n- x\n- y"),
            "<p>a<br>b</p><ul><li>x</li><li>y</li></ul>"
        );
        assert_eq!(
            html_to_text("<p>a&nbsp;b</p><ul><li>x</li></ul>"),
            "a b\n\n- x"
        );
        assert_eq!(text_to_html("<p>keep</p>"), "<p>keep</p>");
        assert_eq!(
            text_to_html("**gras** et *ital* __sous__ ~~bar~~, 3 * 4"),
            "<p><strong>gras</strong> et <em>ital</em> <u>sous</u> <s>bar</s>, 3 * 4</p>"
        );
        assert_eq!(
            text_to_html("**A**\n\n<span style=\"color: red\">b</span>"),
            "<p><strong>A</strong></p><p><span style=\"color: red\">b</span></p>"
        );
        assert_eq!(
            html_to_text("<p><strong>A</strong> <span style=\"color: red\"><em>b</em></span></p>"),
            "**A** *b*"
        );
    }

    #[test]
    fn paris_times() {
        unsafe { std::env::set_var("TEETSH_TIMEZONE", "Europe/Paris") };
        let t = Teetsh::from_env().unwrap();
        let (utc, off) = t.local_to_utc("2026-12-01T08:30").unwrap();
        assert_eq!(utc.to_rfc3339(), "2026-12-01T07:30:00+00:00");
        assert_eq!(off, 60);
        let (utc, off) = t.local_to_utc("2026-06-01T08:30").unwrap();
        assert_eq!(utc.to_rfc3339(), "2026-06-01T06:30:00+00:00");
        assert_eq!(off, 120);
        assert_eq!(
            t.utc_to_local("2026-11-23T07:20:00Z"),
            ("2026-11-23".into(), "08:20".into(), "lundi".into())
        );
    }
}
