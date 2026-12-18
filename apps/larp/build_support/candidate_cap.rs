//! The host candidate stop, for the `cand-cap/` builds that `LARP_RAY_CANDIDATE_CAP=1`
//! selects (off by default; `larp_gpu::shader_replace`).
//!
//! A host ray query's loop (`while (q.Proceed())`) runs once per candidate, where the
//! console's walk counted node visits, so the console's own stop (kept, unchanged) can let
//! one ray run far longer on the host than on the console: a GPU hang on dense geometry
//! (KittyGasm and larp-amd met it in `3592426e3e9142d8`). The capped build ends each
//! query after [`CANDIDATE_CAP`] candidates as a finished one: `Proceed()` is no longer
//! called, so the loop leaves with the committed state as it stands and no cap flag, the
//! same way it leaves when `Proceed()` returns false.
//!
//! It is made from the sources as they are, by the build, so `shaders/replace` and the
//! default builds stay byte for byte what they were: every query `q` gets a thread-private
//! count (`static uint`), set to 0 where `q.TraceRayInline(` starts its trace, and every
//! `q.Proceed()` becomes `(count++ < CAP && q.Proceed())` (HLSL 2021 stops at the first
//! false operand of `&&`, so `Proceed()` is not called past the cap).

/// Candidates a query may take before the capped build ends it (KittyGasm's 4095).
pub(crate) const CANDIDATE_CAP: u32 = 4095;

const TRACE: &str = ".TraceRayInline(";
const PROCEED: &str = ".Proceed()";

/// `source` with the host candidate stop, its counts named `<prefix><query>`; `None`
/// when it has no ray query loop (a capped build would be the same program). `Err` for a
/// trace that does not start a statement of its own (a braceless `if` would then guard
/// only the count's reset).
pub(crate) fn capped(source: &str, prefix: &str) -> Result<Option<String>, String> {
    if !source.contains(PROCEED) {
        return Ok(None);
    }
    let mut queries: Vec<String> = Vec::new();
    let mut body = String::with_capacity(source.len() + source.len() / 16);
    let mut previous_code = String::new();
    for (number, line) in source.split_inclusive('\n').enumerate() {
        let code = line.trim_start();
        if code.starts_with("//") || code.trim().is_empty() {
            body.push_str(line);
            continue;
        }
        let indent = &line[..line.len() - code.len()];
        let mut out = String::with_capacity(line.len() + 64);
        if let Some(query) = statement_target(code, TRACE) {
            let before = previous_code.trim_end();
            if !(before.is_empty() || before.ends_with(';') || before.ends_with('{') || before.ends_with('}')) {
                return Err(format!(
                    "line {}: {query}{TRACE} does not start a statement of its own (after `{before}`)",
                    number + 1
                ));
            }
            out.push_str(indent);
            out.push_str(&format!("{prefix}{query} = 0u; "));
            remember(&mut queries, query);
            out.push_str(code);
        } else {
            out.push_str(line);
        }
        let out = wrap_proceeds(&out, prefix, &mut queries).map_err(|e| format!("line {}: {e}", number + 1))?;
        previous_code = strip_comment(&out).to_owned();
        body.push_str(&out);
    }
    if queries.is_empty() {
        return Ok(None);
    }
    let mut capped = String::with_capacity(body.len() + queries.len() * 48 + 256);
    capped.push_str(&format!(
        "// Host candidate stop (LARP_RAY_CANDIDATE_CAP): each query ends after {CANDIDATE_CAP} candidates.\n"
    ));
    for query in &queries {
        capped.push_str(&format!("static uint {prefix}{query};\n"));
    }
    capped.push_str(&body);
    Ok(Some(capped))
}

/// The prefix of the counts in an include, so they never meet the including file's.
pub(crate) fn include_prefix(stem: &str) -> String {
    let stem: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    format!("larp_cand_{stem}_")
}

/// The prefix of the counts in a program's own source.
pub(crate) const PREFIX: &str = "larp_cand_";

fn remember(queries: &mut Vec<String>, query: &str) {
    if !queries.iter().any(|q| q == query) {
        queries.push(query.to_owned());
    }
}

/// The query `code` (a line without its indent) calls `call` on, when the line starts with it.
fn statement_target<'a>(code: &'a str, call: &str) -> Option<&'a str> {
    let at = code.find(call)?;
    let query = &code[..at];
    (!query.is_empty() && query.chars().all(is_ident)).then_some(query)
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The line's code before a `//` comment.
fn strip_comment(line: &str) -> &str {
    line.find("//").map_or(line, |at| &line[..at])
}

/// Every `q.Proceed()` of the line's code (not of its comment) as the capped call.
fn wrap_proceeds(line: &str, prefix: &str, queries: &mut Vec<String>) -> Result<String, String> {
    let code_end = line.find("//").unwrap_or(line.len());
    let mut out = String::with_capacity(line.len() + 64);
    let mut rest = 0;
    let mut search = 0;
    while let Some(found) = line[search..code_end].find(PROCEED) {
        let at = search + found;
        let start = line[..at].rfind(|c: char| !is_ident(c)).map_or(0, |i| i + 1);
        let query = &line[start..at];
        if query.is_empty() || query.starts_with(|c: char| c.is_ascii_digit()) {
            return Err(format!("{PROCEED} without a query before it"));
        }
        out.push_str(&line[rest..start]);
        out.push_str(&format!("({prefix}{query}++ < {CANDIDATE_CAP}u && {query}{PROCEED})"));
        remember(queries, query);
        rest = at + PROCEED.len();
        search = rest;
    }
    out.push_str(&line[rest..]);
    Ok(out)
}
