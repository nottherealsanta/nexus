//! The files a `patch` call touches, by the grammar of `tools/patch.parse_patch` (that tool lives in a
//! crate above this one). `None` is a patch the tool refuses.

use nx_base::compat::py_strip;

const MAX_PATCH_CHARS: usize = 1_000_000;

pub(crate) fn paths(text: &str) -> Option<Vec<String>> {
    if text.chars().count() > MAX_PATCH_CHARS {
        return None;
    }
    let text = text.trim_matches('\n').replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() < 2 || py_strip(lines[0]) != "*** Begin Patch" || py_strip(lines[lines.len() - 1]) != "*** End Patch"
    {
        return None;
    }
    let (mut i, end) = (1, lines.len() - 1);
    let (mut paths, mut ops) = (Vec::new(), 0);
    let mut push = |path: &str| {
        if !path.is_empty() {
            paths.push(path.to_string());
        }
    };
    while i < end {
        let line = lines[i];
        if let Some(path) = line.strip_prefix("*** Add File: ") {
            push(py_strip(path));
            i += 1;
            while i < end && !lines[i].starts_with("*** ") {
                if !lines[i].starts_with('+') {
                    return None;
                }
                i += 1;
            }
        } else if let Some(path) = line.strip_prefix("*** Delete File: ") {
            push(py_strip(path));
            i += 1;
        } else if let Some(path) = line.strip_prefix("*** Update File: ") {
            push(py_strip(path));
            i += 1;
            let mut moved = false;
            if i < end
                && let Some(to) = lines[i].strip_prefix("*** Move to: ")
            {
                let to = py_strip(to);
                moved = !to.is_empty();
                push(to);
                i += 1;
            }
            let mut hunks = false;
            while i < end && (!lines[i].starts_with("*** ") || lines[i] == "*** End of File") {
                let current = lines[i];
                if current.starts_with("@@") {
                    hunks = true;
                } else if current == "*** End of File" {
                    if !hunks {
                        return None;
                    }
                } else {
                    hunks = true;
                    if !current.is_empty() && !current.starts_with([' ', '-', '+']) {
                        return None;
                    }
                }
                i += 1;
            }
            if !hunks && !moved {
                return None;
            }
        } else if py_strip(line).is_empty() {
            i += 1;
            continue;
        } else {
            return None;
        }
        ops += 1;
    }
    (ops > 0).then_some(paths)
}
