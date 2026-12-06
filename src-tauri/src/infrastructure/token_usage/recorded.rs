//! Exact usage metadata from provider records; transcript content is never deserialized.
use crate::domain::token_usage::{retention_start, TokenCounts, TokenLedger};
use crate::domain::types::ProviderId;
use chrono::{DateTime, Local};
use serde::Deserialize;
use std::{borrow::Cow, collections::BTreeMap};

const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_MODEL_BYTES: usize = 96;
const MAX_MODELS_PER_TURN: usize = 64;
const GROK_SESSION_UPDATE: &str = "_x.ai/session/update";

pub(super) fn ingest(provider: ProviderId, line: &[u8], scope: &str, owner: &str, ledger: &mut TokenLedger, now: DateTime<Local>) -> Result<(), ()> {
    if line.iter().all(u8::is_ascii_whitespace) { return Ok(()); }
    match provider {
        ProviderId::Agy => agy(line, scope, owner, ledger, now),
        ProviderId::Claude => claude(line, owner, ledger, now),
        ProviderId::Grok => grok(line, owner, ledger, now),
        _ => serde_json::from_slice::<serde::de::IgnoredAny>(line).map(|_| ()).map_err(|_| ()),
    }
}

fn identifier(v: &str) -> Result<&str, ()> {
    (!v.is_empty() && v.len() <= MAX_IDENTIFIER_BYTES && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
        .then_some(v).ok_or(())
}
fn model(v: Option<String>) -> Result<Option<String>, ()> {
    match v {
        Some(s) if s.trim().is_empty() || s.len() > MAX_MODEL_BYTES || s.chars().any(char::is_control) => Err(()),
        other => Ok(other),
    }
}
fn timestamp(v: Option<&str>) -> Result<DateTime<Local>, ()> {
    DateTime::parse_from_rfc3339(v.ok_or(())?).map(|d| d.with_timezone(&Local)).map_err(|_| ())
}
fn checked_sum(vals: &[Option<u64>]) -> Result<Option<u64>, ()> {
    let (mut sum, mut complete) = (0u64, true);
    for v in vals { match v { Some(x) => sum = sum.checked_add(*x).ok_or(())?, None => complete = false } }
    Ok(complete.then_some(sum))
}
fn valid_counts(c: TokenCounts) -> Result<TokenCounts, ()> {
    let cache = checked_sum(&[c.cache_read, c.cache_write])?;
    if !c.valid() || c.input.zip(c.cache_write).is_some_and(|(i, w)| w > i) || c.input.zip(cache).is_some_and(|(i, x)| x > i)
        || [c.input, c.cache_read, c.cache_write, c.output, c.reasoning].iter().all(Option::is_none)
    { Err(()) } else { Ok(c) }
}

#[derive(Deserialize)]
struct AgyHeader<'a> { #[serde(rename = "type", borrow)] kind: Option<Cow<'a, str>>, #[serde(borrow)] status: Option<Cow<'a, str>>, #[serde(borrow)] source: Option<Cow<'a, str>> }
#[derive(Deserialize)]
struct AgyLine<'a> {
    #[serde(flatten, borrow)] h: AgyHeader<'a>, step_index: Option<u64>, #[serde(borrow)] created_at: Option<Cow<'a, str>>,
    input_tokens: Option<u64>, cache_read_tokens: Option<u64>, output_tokens: Option<u64>,
    #[serde(borrow)] model: Option<Cow<'a, str>>, #[serde(borrow)] model_name: Option<Cow<'a, str>>,
}
fn agy_matches(h: &AgyHeader<'_>) -> bool {
    h.kind.as_deref() == Some("PLANNER_RESPONSE") && h.status.as_deref() == Some("DONE") && h.source.as_deref() == Some("MODEL")
}
fn agy(line: &[u8], scope: &str, owner: &str, ledger: &mut TokenLedger, now: DateTime<Local>) -> Result<(), ()> {
    let rec: AgyLine<'_> = match serde_json::from_slice(line) {
        Ok(r) => r,
        Err(_) => return if agy_matches(&serde_json::from_slice::<AgyHeader>(line).map_err(|_| ())?) { Err(()) } else { Ok(()) },
    };
    if !agy_matches(&rec.h) { return Ok(()); }
    let at = timestamp(rec.created_at.as_deref())?;
    if at.date_naive() < retention_start(now) { return Ok(()); }
    let key = format!("{}:{}", identifier(scope)?, rec.step_index.ok_or(())?);
    if rec.model.is_some() && rec.model_name.is_some() && rec.model.as_deref() != rec.model_name.as_deref() { return Err(()); }
    let m = model(rec.model.or(rec.model_name).map(Cow::into_owned))?;
    let counts = valid_counts(TokenCounts { input: checked_sum(&[rec.input_tokens, rec.cache_read_tokens])?, cache_read: rec.cache_read_tokens, output: rec.output_tokens, ..Default::default() })?;
    ledger.replace_event(owner, &key, at, vec![(m, counts)]);
    Ok(())
}

#[derive(Deserialize)]
struct ClaudeHeader<'a> { #[serde(rename = "type", borrow)] kind: Option<Cow<'a, str>>, #[serde(rename = "isApiErrorMessage")] api_error: Option<bool> }
#[derive(Deserialize)]
struct ClaudeLine<'a> {
    #[serde(flatten, borrow)] h: ClaudeHeader<'a>, #[serde(borrow)] timestamp: Option<Cow<'a, str>>,
    #[serde(rename = "sessionId", alias = "session_id", borrow)] session: Option<Cow<'a, str>>,
    #[serde(rename = "requestId", borrow)] request: Option<Cow<'a, str>>, #[serde(borrow)] message: Option<ClaudeMsg<'a>>,
}
#[derive(Deserialize)]
struct ClaudeMsg<'a> { #[serde(borrow)] id: Option<Cow<'a, str>>, #[serde(borrow)] model: Option<Cow<'a, str>>, usage: Option<ClaudeUsage> }
#[derive(Deserialize)]
struct ClaudeUsage { input_tokens: Option<u64>, output_tokens: Option<u64>, cache_creation_input_tokens: Option<u64>, cache_read_input_tokens: Option<u64> }

fn claude(line: &[u8], owner: &str, ledger: &mut TokenLedger, now: DateTime<Local>) -> Result<(), ()> {
    let rec: ClaudeLine<'_> = match serde_json::from_slice(line) {
        Ok(r) => r,
        Err(_) => {
            let h: ClaudeHeader = serde_json::from_slice(line).map_err(|_| ())?;
            return if h.kind.as_deref() != Some("assistant") || h.api_error == Some(true) { Ok(()) } else { Err(()) };
        }
    };
    if rec.h.kind.as_deref() != Some("assistant") || rec.h.api_error == Some(true) { return Ok(()); }
    let msg = rec.message.ok_or(())?;
    if matches!(msg.model.as_deref(), Some("<synthetic>" | "synthetic")) { return Ok(()); }
    let at = timestamp(rec.timestamp.as_deref())?;
    if at.date_naive() < retention_start(now) { return Ok(()); }
    let session = identifier(rec.session.as_deref().ok_or(())?)?;
    let response = identifier(msg.id.as_deref().or(rec.request.as_deref()).ok_or(())?)?;
    let u = msg.usage.ok_or(())?;
    let counts = valid_counts(TokenCounts {
        input: checked_sum(&[u.input_tokens, u.cache_read_input_tokens, u.cache_creation_input_tokens])?,
        cache_read: u.cache_read_input_tokens, cache_write: u.cache_creation_input_tokens, output: u.output_tokens, reasoning: None,
    })?;
    ledger.upsert(owner, &format!("{session}:{response}"), at, model(msg.model.map(Cow::into_owned))?, counts);
    Ok(())
}

#[derive(Deserialize)]
struct GrokEnv<'a> { #[serde(borrow)] method: Option<Cow<'a, str>>, timestamp: Option<i64>, #[serde(borrow)] params: Option<GrokParams<'a>> }
#[derive(Deserialize)]
struct GrokParams<'a> { #[serde(rename = "sessionId", borrow)] session: Option<Cow<'a, str>>, #[serde(borrow)] update: Option<GrokUpdate<'a>> }
#[derive(Deserialize)]
struct GrokUpdate<'a> { #[serde(rename = "sessionUpdate", borrow)] kind: Option<Cow<'a, str>>, #[serde(borrow)] prompt_id: Option<Cow<'a, str>>, usage: Option<GrokUsage> }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrokUsage {
    input_tokens: Option<u64>, output_tokens: Option<u64>, total_tokens: Option<u64>,
    cached_read_tokens: Option<u64>, cache_creation_tokens: Option<u64>, reasoning_tokens: Option<u64>,
    model_usage: Option<BTreeMap<String, GrokUsage>>,
}
impl GrokUsage {
    fn counts(&self) -> Result<TokenCounts, ()> {
        let c = valid_counts(TokenCounts { input: self.input_tokens, cache_read: self.cached_read_tokens, cache_write: self.cache_creation_tokens, output: self.output_tokens, reasoning: self.reasoning_tokens })?;
        if self.total_tokens.zip(c.total()).is_some_and(|(t, s)| t != s) { Err(()) } else { Ok(c) }
    }
}

fn grok(line: &[u8], owner: &str, ledger: &mut TokenLedger, now: DateTime<Local>) -> Result<(), ()> {
    let rec: GrokEnv<'_> = match serde_json::from_slice(line) {
        Ok(r) => r,
        Err(_) => {
            let v: serde_json::Value = serde_json::from_slice(line).map_err(|_| ())?;
            let matches = v.get("method").and_then(|x| x.as_str()) == Some(GROK_SESSION_UPDATE)
                && v.pointer("/params/update/sessionUpdate").and_then(|x| x.as_str()) == Some("turn_completed");
            return if matches { Err(()) } else { Ok(()) };
        }
    };
    if rec.method.as_deref() != Some(GROK_SESSION_UPDATE) { return Ok(()); }
    let (Some(params), Some(upd)) = (rec.params.as_ref(), rec.params.as_ref().and_then(|p| p.update.as_ref())) else { return Ok(()); };
    if upd.kind.as_deref() != Some("turn_completed") { return Ok(()); }
    let at = DateTime::from_timestamp(rec.timestamp.ok_or(())?, 0).ok_or(())?.with_timezone(&Local);
    if at.date_naive() < retention_start(now) { return Ok(()); }
    let (session, prompt, usage) = (identifier(params.session.as_deref().ok_or(())?)?, identifier(upd.prompt_id.as_deref().ok_or(())?)?, upd.usage.as_ref().ok_or(())?);
    let has_models = usage.model_usage.as_ref().is_some_and(|m| !m.is_empty());
    let all_top_none = [usage.input_tokens, usage.output_tokens, usage.cached_read_tokens, usage.cache_creation_tokens, usage.reasoning_tokens].iter().all(Option::is_none);
    let totals = if has_models && all_top_none { TokenCounts::default() } else { usage.counts()? };
    let mut rows = Vec::new();
    if let Some(models) = usage.model_usage.as_ref().filter(|m| !m.is_empty()) {
        if models.len() > MAX_MODELS_PER_TURN { return Err(()); }
        let (mut ins, mut outs) = (Vec::new(), Vec::new());
        for (name, u) in models {
            if u.model_usage.is_some() { return Err(()); }
            let c = u.counts()?;
            ins.push(c.input); outs.push(c.output);
            rows.push((model(Some(name.clone()))?, c));
        }
        let (isum, osum) = (checked_sum(&ins)?, checked_sum(&outs)?);
        for (s, t) in [(isum, totals.input), (osum, totals.output), (checked_sum(&[isum, osum])?, usage.total_tokens)] {
            if s.zip(t).is_some_and(|(a, b)| a != b) { return Err(()); }
        }
    } else { rows.push((None, totals)); }
    ledger.replace_event(owner, &format!("{session}:{prompt}"), at, rows);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::token_usage::TokenUsageStatus;
    use chrono::TimeZone;
    use serde_json::{json, Value};

    fn now() -> DateTime<Local> { Local.with_ymd_and_hms(2026, 10, 19, 12, 0, 0).unwrap() }
    fn add(p: ProviderId, v: &Value, l: &mut TokenLedger) -> Result<(), ()> { ingest(p, &serde_json::to_vec(v).unwrap(), "conv", "file", l, now()) }
    fn today(l: &TokenLedger) -> crate::domain::token_usage::TokenPeriod { l.summarize(now(), TokenUsageStatus::Ready, &[]).today }
    fn agy_rec() -> Value { json!({"type":"PLANNER_RESPONSE","status":"DONE","source":"MODEL","step_index":1,"created_at":now().to_rfc3339(),"input_tokens":10,"cache_read_tokens":90,"output_tokens":20,"text":"secret"}) }
    fn claude_rec() -> Value { json!({"type":"assistant","sessionId":"session","timestamp":now().to_rfc3339(),"uuid":"c1","requestId":"req","message":{"id":"msg_1","model":"claude-sonnet","usage":{"input_tokens":10,"cache_read_input_tokens":80,"cache_creation_input_tokens":10,"output_tokens":20},"content":"secret"}}) }
    fn grok_rec() -> Value { json!({"timestamp":now().timestamp(),"method":GROK_SESSION_UPDATE,"params":{"sessionId":"session","update":{"sessionUpdate":"turn_completed","prompt_id":"p1","usage":{"inputTokens":100,"outputTokens":20,"totalTokens":120,"cachedReadTokens":80,"cacheCreationTokens":10,"reasoningTokens":5,"modelUsage":{"grok-4.7":{"inputTokens":100,"outputTokens":20,"totalTokens":120,"cachedReadTokens":80,"cacheCreationTokens":10,"reasoningTokens":5}}}}}}) }

    #[test]
    fn agy_claude_and_grok_normalization_dedup_and_replacement() {
        for rev in [false, true] {
            let mut l = TokenLedger::default();
            let raw = agy_rec(); let mut enr = raw.clone(); enr["model_name"] = json!("gemini-3.6-flash");
            let mut recs = vec![("transcript", raw), ("z-hook", enr)];
            if rev { recs.reverse(); }
            for (o, r) in recs { ingest(ProviderId::Agy, &serde_json::to_vec(&r).unwrap(), "conv", o, &mut l, now()).unwrap(); }
            assert_eq!((today(&l).totals.total(), today(&l).models[0].model.as_deref()), (Some(120), Some("gemini-3.6-flash")));
        }
        let mut l = TokenLedger::default();
        let mut ar = agy_rec(); ar["model_name"] = json!("a"); ar["model"] = json!("b");
        assert!(add(ProviderId::Agy, &ar, &mut l).is_err());

        let mut cr = claude_rec();
        add(ProviderId::Claude, &cr, &mut l).unwrap();
        cr["uuid"] = json!("c2");
        add(ProviderId::Claude, &cr, &mut l).unwrap();
        let cp = today(&l);
        assert_eq!((cp.totals.input, cp.totals.cache_read, cp.totals.cache_write, cp.totals.total()), (Some(100), Some(80), Some(10), Some(120)));

        let mut gl = TokenLedger::default();
        let mut gr = grok_rec();
        gr["params"]["update"]["usage"].as_object_mut().unwrap().remove("modelUsage");
        add(ProviderId::Grok, &gr, &mut gl).unwrap();
        assert_eq!(today(&gl).models[0].model, None);
        add(ProviderId::Grok, &grok_rec(), &mut gl).unwrap();
        assert_eq!((today(&gl).models.len(), today(&gl).models[0].model.as_deref()), (1, Some("grok-4.7")));
        let mut m2 = grok_rec();
        m2["params"]["update"]["usage"] = json!({"modelUsage":{"grok-a":{"inputTokens":60,"outputTokens":15}}});
        add(ProviderId::Grok, &m2, &mut gl).unwrap();
        assert_eq!(today(&gl).totals.total(), Some(75));
    }

    #[test]
    fn rejects_invalid_counts_ids_models_and_ignores_irrelevant_records() {
        let mut l = TokenLedger::default();
        for u in [json!({"inputTokens":10,"cachedReadTokens":11}), json!({"inputTokens":10,"cachedReadTokens":6,"cacheCreationTokens":5}), json!({"outputTokens":10,"reasoningTokens":11}), json!({"inputTokens":u64::MAX,"outputTokens":1}), json!({"inputTokens":10,"outputTokens":2,"totalTokens":13}), json!({"inputTokens":-1,"outputTokens":2})] {
            let mut r = grok_rec(); r["params"]["update"]["usage"] = u;
            assert!(add(ProviderId::Grok, &r, &mut l).is_err());
        }
        for id in ["", "a:b", "a\nb", &"a".repeat(MAX_IDENTIFIER_BYTES + 1)] {
            let mut r = claude_rec(); r["sessionId"] = json!(id);
            assert!(add(ProviderId::Claude, &r, &mut l).is_err());
        }
        for name in ["", " \t", "bad\nmodel", &"a".repeat(MAX_MODEL_BYTES + 1)] {
            let mut r = claude_rec(); r["message"]["model"] = json!(name);
            assert!(add(ProviderId::Claude, &r, &mut l).is_err());
        }
        for (p, r) in [
            (ProviderId::Claude, json!({"type":"progress","data":claude_rec()})),
            (ProviderId::Grok, json!({"method":GROK_SESSION_UPDATE,"params":{"update":{"sessionUpdate":"agent_message_chunk","usage":"x"}}})),
            (ProviderId::Agy, json!({"type":"PLANNER_RESPONSE","status":"RUNNING","source":"MODEL","input_tokens":"bad"})),
        ] { add(p, &r, &mut l).unwrap(); }
        let mut syn = claude_rec(); syn["message"]["model"] = json!("<synthetic>");
        add(ProviderId::Claude, &syn, &mut l).unwrap();
        assert!(today(&l).models.is_empty());
        assert!(ingest(ProviderId::Agy, b"not-json", "c", "f", &mut l, now()).is_err());
    }
}
