//! Path helpers shared across modules: existence predicates, `~` expansion, symlink resolution, the Git checkout around a directory, and segment depth and containment for project-relative paths.
//!
//! `join`, `normalize`, `resolve`, `relative`, `dirname`, `basename`, and `extname` reproduce the functions of the same names in Node's POSIX `path` module exactly, edge cases included, so `.` and `..` collapse the way Node collapses them.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::text_utils::js_trim;

pub const SEP: &str = "/";

/// Expands only `~` and `~/…`; `~user` forms are returned unchanged.
pub fn expand_user(raw: &str) -> String {
    if raw == "~" {
        return home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return join(&[&home_dir(), rest]);
    }
    raw.to_string()
}

pub fn is_file(file_path: &str) -> bool {
    fs::metadata(file_path).is_ok_and(|metadata| metadata.is_file())
}

pub fn is_directory(file_path: &str) -> bool {
    fs::metadata(file_path).is_ok_and(|metadata| metadata.is_dir())
}

/// Resolves symlinks for existing paths; missing paths fall back to `resolve` instead of failing.
pub fn canonical_path(root: &str) -> String {
    match fs::canonicalize(root) {
        Ok(canonical) => canonical.to_string_lossy().into_owned(),
        Err(_) => resolve(&[root]),
    }
}

/// The top directory of the Git checkout holding `directory`; `None` outside a checkout or when Git cannot run.
pub fn git_checkout_root(directory: &str) -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(directory)
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let top = js_trim(&stdout);
    (output.status.success() && !top.is_empty()).then(|| top.to_string())
}

/// Counts the non-empty `/`-separated segments of a project-relative path.
pub fn path_depth(value: &str) -> usize {
    value
        .split('/')
        .filter(|segment| !segment.is_empty())
        .count()
}

/// Whether a path from `relative` climbs out of its base, as `..` and `../a` do; a name that only starts with `..`, such as `..a`, stays inside.
pub fn is_outside_root(relative_path: &str) -> bool {
    relative_path == ".." || relative_path.starts_with("../")
}

/// Whether a project-relative path is `directory` or lies under it; an empty `directory` is the project root and contains every path.
pub fn is_within_directory(file_path: &str, directory: &str) -> bool {
    directory.is_empty()
        || file_path == directory
        || file_path
            .strip_prefix(directory)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The non-empty parts joined by `/`, then normalized; `"."` when nothing remains.
pub fn join(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        return ".".to_string();
    }
    normalize(&joined)
}

/// Collapses `.`, `..`, and repeated slashes, keeps one trailing slash, and turns an empty result into `"."`.
pub fn normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let absolute = path.starts_with('/');
    let trailing_separator = path.ends_with('/');
    let mut normalized = normalize_string(path, !absolute);
    if normalized.is_empty() {
        if absolute {
            return "/".to_string();
        }
        return if trailing_separator { "./" } else { "." }.to_string();
    }
    if trailing_separator {
        normalized.push('/');
    }
    if absolute {
        format!("/{normalized}")
    } else {
        normalized
    }
}

/// The rightmost absolute part, or the current directory, with every later part applied, normalized and without a trailing slash.
///
/// Panics when the current directory cannot be read.
pub fn resolve(parts: &[&str]) -> String {
    let mut resolved = String::new();
    let mut absolute = false;
    let cwd = || {
        env::current_dir()
            .expect("the current directory is readable")
            .to_string_lossy()
            .into_owned()
    };
    for part in parts
        .iter()
        .rev()
        .map(|part| part.to_string())
        .chain(std::iter::once_with(cwd))
    {
        if part.is_empty() {
            continue;
        }
        resolved = format!("{part}/{resolved}");
        absolute = part.starts_with('/');
        if absolute {
            break;
        }
    }
    let normalized = normalize_string(&resolved, !absolute);
    if absolute {
        return format!("/{normalized}");
    }
    if normalized.is_empty() {
        ".".to_string()
    } else {
        normalized
    }
}

/// The path from `from` to `to` after resolving both, `""` when they are the same directory.
pub fn relative(from: &str, to: &str) -> String {
    if from == to {
        return String::new();
    }
    let from = resolve(&[from]);
    let to = resolve(&[to]);
    if from == to {
        return String::new();
    }
    // Both start with `/`, which the comparison skips.
    let from_bytes = &from.as_bytes()[1..];
    let to_bytes = &to.as_bytes()[1..];
    let length = from_bytes.len().min(to_bytes.len());
    let mut last_common_separator: isize = -1;
    let mut index = 0;
    while index < length {
        if from_bytes[index] != to_bytes[index] {
            break;
        }
        if from_bytes[index] == b'/' {
            last_common_separator = index as isize;
        }
        index += 1;
    }
    if index == length {
        if to_bytes.len() > length {
            if to_bytes[index] == b'/' {
                return to[1 + index + 1..].to_string();
            }
            if index == 0 {
                return to[1 + index..].to_string();
            }
        } else if from_bytes.len() > length {
            if from_bytes[index] == b'/' {
                last_common_separator = index as isize;
            } else if index == 0 {
                last_common_separator = 0;
            }
        }
    }
    let mut out = String::new();
    let up_start = (last_common_separator + 1) as usize;
    for position in up_start..=from_bytes.len() {
        if position == from_bytes.len() || from_bytes[position] == b'/' {
            out.push_str(if out.is_empty() { ".." } else { "/.." });
        }
    }
    let rest_start = (1 + last_common_separator) as usize;
    format!("{out}{}", &to[rest_start..])
}

/// Everything before the last segment, ignoring trailing slashes; `"."` for a bare name and `"/"` at the root.
pub fn dirname(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.is_empty() {
        return ".".to_string();
    }
    let has_root = bytes[0] == b'/';
    let mut end = None;
    let mut matched_slash = true;
    for index in (1..bytes.len()).rev() {
        if bytes[index] == b'/' {
            if !matched_slash {
                end = Some(index);
                break;
            }
        } else {
            matched_slash = false;
        }
    }
    match end {
        None => if has_root { "/" } else { "." }.to_string(),
        Some(1) if has_root => "//".to_string(),
        Some(end) => path[..end].to_string(),
    }
}

/// The last segment, ignoring trailing slashes, with `suffix` removed when the segment ends with it and is not only it.
pub fn basename(path: &str, suffix: Option<&str>) -> String {
    let bytes = path.as_bytes();
    let mut start = 0;
    let mut matched_slash = true;
    if let Some(suffix) = suffix.filter(|suffix| !suffix.is_empty() && suffix.len() <= path.len()) {
        if suffix == path {
            return String::new();
        }
        let suffix = suffix.as_bytes();
        let mut suffix_index = suffix.len() as isize - 1;
        let mut end: Option<usize> = None;
        let mut first_non_slash_end = 0;
        for index in (0..bytes.len()).rev() {
            let byte = bytes[index];
            if byte == b'/' {
                if !matched_slash {
                    start = index + 1;
                    break;
                }
                continue;
            }
            if matched_slash {
                matched_slash = false;
                first_non_slash_end = index + 1;
            }
            if suffix_index >= 0 {
                if byte == suffix[suffix_index as usize] {
                    suffix_index -= 1;
                    if suffix_index == -1 {
                        end = Some(index);
                    }
                } else {
                    suffix_index = -1;
                    end = Some(first_non_slash_end);
                }
            }
        }
        let end = match end {
            Some(end) if end == start => first_non_slash_end,
            Some(end) => end,
            None => bytes.len(),
        };
        return path[start..end].to_string();
    }
    let mut end = None;
    for index in (0..bytes.len()).rev() {
        if bytes[index] == b'/' {
            if !matched_slash {
                start = index + 1;
                break;
            }
        } else if end.is_none() {
            matched_slash = false;
            end = Some(index + 1);
        }
    }
    end.map_or(String::new(), |end| path[start..end].to_string())
}

/// The last segment from its last `.`, `""` when it has none or is a dotfile such as `.env` or `..`.
pub fn extname(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut start_dot: Option<usize> = None;
    let mut start_part = 0;
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    // 0: no character before the last dot yet, 1: only dots, -1: something else.
    let mut pre_dot_state = 0;
    for index in (0..bytes.len()).rev() {
        let byte = bytes[index];
        if byte == b'/' {
            if !matched_slash {
                start_part = index + 1;
                break;
            }
            continue;
        }
        if end.is_none() {
            matched_slash = false;
            end = Some(index + 1);
        }
        if byte == b'.' {
            if start_dot.is_none() {
                start_dot = Some(index);
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot.is_some() {
            pre_dot_state = -1;
        }
    }
    let (Some(start_dot), Some(end)) = (start_dot, end) else {
        return String::new();
    };
    if pre_dot_state == 0
        || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part + 1)
    {
        return String::new();
    }
    path[start_dot..end].to_string()
}

pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// `HOME` when set, even to an empty value, else the account's home directory.
pub fn home_dir() -> String {
    env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(env::home_dir)
        .map(|home| home.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The segments of `path` rejoined with `.`, `..`, and empty segments resolved and no leading or trailing slash, which callers add back; a `..` that would climb above the start is kept only when `allow_above_root`.
fn normalize_string(path: &str, allow_above_root: bool) -> String {
    let bytes = path.as_bytes();
    let mut result = String::new();
    let mut last_segment_length = 0;
    let mut last_slash: isize = -1;
    let mut dots: isize = 0;
    let mut code = 0u8;
    for index in 0..=bytes.len() {
        if index < bytes.len() {
            code = bytes[index];
        } else if code == b'/' {
            break;
        } else {
            code = b'/';
        }
        if code == b'/' {
            let position = index as isize;
            if last_slash == position - 1 || dots == 1 {
                // An empty or `.` segment adds nothing.
            } else if dots == 2 {
                if result.len() < 2 || last_segment_length != 2 || !result.ends_with("..") {
                    if result.len() > 2 {
                        match result.rfind('/') {
                            None => {
                                result.clear();
                                last_segment_length = 0;
                            }
                            Some(cut) => {
                                result.truncate(cut);
                                last_segment_length =
                                    result.len() - result.rfind('/').map_or(0, |slash| slash + 1);
                            }
                        }
                        last_slash = position;
                        dots = 0;
                        continue;
                    } else if !result.is_empty() {
                        result.clear();
                        last_segment_length = 0;
                        last_slash = position;
                        dots = 0;
                        continue;
                    }
                }
                if allow_above_root {
                    result.push_str(if result.is_empty() { ".." } else { "/.." });
                    last_segment_length = 2;
                }
            } else {
                let segment = &path[(last_slash + 1) as usize..index];
                if !result.is_empty() {
                    result.push('/');
                }
                result.push_str(segment);
                last_segment_length = index - (last_slash + 1) as usize;
            }
            last_slash = position;
            dots = 0;
        } else if code == b'.' && dots != -1 {
            dots += 1;
        } else {
            dots = -1;
        }
    }
    result
}
