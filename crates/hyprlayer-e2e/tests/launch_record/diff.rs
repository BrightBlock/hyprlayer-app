use std::collections::{BTreeMap, BTreeSet};

use hyprlayer_e2e::{Value, json};
use serde_json::Map;

pub fn diff_against(base: &Value, actual: &Value) -> Value {
    let diff = match diff_inner(base, actual) {
        Some(value) => value,
        None => match base {
            Value::Object(_) => json!({}),
            Value::Array(_) => json!([]),
            _ => json!({ "=": actual }),
        },
    };
    let rebuilt = apply_diff(base, &diff);
    assert_eq!(
        rebuilt, *actual,
        "launch_record diff must reconstruct the exact value"
    );
    diff
}

pub fn diff_launches(base: &Value, launches: &[Value]) -> Value {
    Value::Array(launches.iter().map(|l| diff_against(base, l)).collect())
}

fn diff_inner(base: &Value, actual: &Value) -> Option<Value> {
    if base == actual {
        return None;
    }
    match (base, actual) {
        (Value::Object(b), Value::Object(a)) => Some(diff_objects(b, a)),
        (Value::Array(b), Value::Array(a)) => Some(diff_arrays(b, a)),
        (b, a) if same_scalar_kind(b, a) => Some(a.clone()),
        (_, a) => Some(json!({ "=": a })),
    }
}

fn same_scalar_kind(a: &Value, b: &Value) -> bool {
    matches!(
        (a, b),
        (Value::String(_), Value::String(_))
            | (Value::Number(_), Value::Number(_))
            | (Value::Bool(_), Value::Bool(_))
            | (Value::Null, Value::Null)
    )
}

fn diff_objects(base: &Map<String, Value>, actual: &Map<String, Value>) -> Value {
    let mut keys: BTreeSet<&str> = base.keys().map(String::as_str).collect();
    keys.extend(actual.keys().map(String::as_str));
    let mut out = Map::new();
    for key in keys {
        assert!(
            !key.starts_with(['+', '-']) && key != "=",
            "launch_record diff key collides with diff prefix: {key}"
        );
        match (base.get(key), actual.get(key)) {
            (Some(_), None) => {
                out.insert(format!("-{key}"), json!("<removed>"));
            }
            (None, Some(v)) => {
                out.insert(format!("+{key}"), v.clone());
            }
            (Some(b), Some(a)) => {
                if let Some(sub) = diff_inner(b, a) {
                    out.insert(key.to_string(), sub);
                }
            }
            (None, None) => {}
        }
    }
    Value::Object(out)
}

fn diff_arrays(base: &[Value], actual: &[Value]) -> Value {
    let anchors = lcs_anchors(base, actual);
    let mut ops = Vec::new();
    let (mut bi, mut aj) = (0usize, 0usize);
    for (next_b, next_a) in anchors
        .into_iter()
        .chain(std::iter::once((base.len(), actual.len())))
    {
        emit_run(base, actual, bi..next_b, aj..next_a, &mut ops);
        bi = next_b + 1;
        aj = next_a + 1;
    }
    Value::Array(ops)
}

fn lcs_anchors(base: &[Value], actual: &[Value]) -> Vec<(usize, usize)> {
    let (m, n) = (base.len(), actual.len());
    let mut dp = vec![vec![0u32; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if base[i] == actual[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < m && j < n {
        if base[i] == actual[j] {
            out.push((i, j));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn emit_run(
    base: &[Value],
    actual: &[Value],
    b_range: std::ops::Range<usize>,
    a_range: std::ops::Range<usize>,
    ops: &mut Vec<Value>,
) {
    let b_len = b_range.len();
    let a_len = a_range.len();
    let paired = b_len.min(a_len);
    for k in 0..paired {
        let bi = b_range.start + k;
        let aj = a_range.start + k;
        if base[bi].is_object() && actual[aj].is_object() {
            let sub = diff_inner(&base[bi], &actual[aj])
                .expect("non-matching object elements in diff run must differ");
            ops.push(json!({ "~": [bi, aj], "diff": sub }));
        } else {
            ops.push(remove_op(bi, &base[bi]));
            ops.push(insert_op(aj, &actual[aj]));
        }
    }
    for (bi, item) in base
        .iter()
        .enumerate()
        .take(b_range.end)
        .skip(b_range.start + paired)
    {
        ops.push(remove_op(bi, item));
    }
    for (aj, item) in actual
        .iter()
        .enumerate()
        .take(a_range.end)
        .skip(a_range.start + paired)
    {
        ops.push(insert_op(aj, item));
    }
}

fn remove_op(index: usize, value: &Value) -> Value {
    match value.as_str() {
        Some(text) => Value::String(format!("-@{index}: {text}")),
        None => json!({ "-": index }),
    }
}

fn insert_op(index: usize, value: &Value) -> Value {
    match value.as_str() {
        Some(text) => Value::String(format!("+@{index}: {text}")),
        None => json!({ "+": index, "val": value }),
    }
}

fn apply_diff(base: &Value, diff: &Value) -> Value {
    if let Some(obj) = diff.as_object()
        && obj.len() == 1
        && let Some(replaced) = obj.get("=")
    {
        return replaced.clone();
    }
    match (base, diff) {
        (Value::Object(b), Value::Object(d)) => apply_object_diff(b, d),
        (Value::Array(b), Value::Array(d)) => apply_array_diff(b, d),
        (_, other) => other.clone(),
    }
}

fn apply_object_diff(base: &Map<String, Value>, diff: &Map<String, Value>) -> Value {
    let mut out = base.clone();
    for (key, value) in diff {
        if let Some(removed) = key.strip_prefix('-') {
            out.remove(removed);
        } else if let Some(added) = key.strip_prefix('+') {
            out.insert(added.to_string(), value.clone());
        } else {
            let existing = out
                .get(key)
                .expect("modified diff key must exist in base object");
            let next = apply_diff(existing, value);
            out.insert(key.clone(), next);
        }
    }
    Value::Object(out)
}

fn apply_array_diff(base: &[Value], ops: &[Value]) -> Value {
    let mut consumed = BTreeSet::new();
    let mut placed: BTreeMap<usize, Value> = BTreeMap::new();
    for op in ops {
        if let Some(text) = op.as_str() {
            if let Some(rest) = text.strip_prefix("-@")
                && let Some((idx, _)) = rest.split_once(": ")
                && let Ok(bi) = idx.parse::<usize>()
            {
                consumed.insert(bi);
            } else if let Some(rest) = text.strip_prefix("+@")
                && let Some((idx, val)) = rest.split_once(": ")
                && let Ok(aj) = idx.parse::<usize>()
            {
                placed.insert(aj, Value::String(val.to_string()));
            }
        } else if let Some(obj) = op.as_object() {
            if let Some(bi) = obj.get("-").and_then(Value::as_u64) {
                consumed.insert(bi as usize);
            } else if let Some(aj) = obj.get("+").and_then(Value::as_u64)
                && let Some(val) = obj.get("val")
            {
                placed.insert(aj as usize, val.clone());
            } else if let Some(pair) = obj.get("~").and_then(Value::as_array)
                && pair.len() == 2
                && let (Some(bi), Some(aj)) = (pair[0].as_u64(), pair[1].as_u64())
                && let Some(sub) = obj.get("diff")
            {
                consumed.insert(bi as usize);
                placed.insert(aj as usize, apply_diff(&base[bi as usize], sub));
            }
        }
    }
    let mut kept = base
        .iter()
        .enumerate()
        .filter(|(i, _)| !consumed.contains(i))
        .map(|(_, v)| v.clone());
    let total = (base.len() - consumed.len()) + placed.len();
    let mut out = Vec::with_capacity(total);
    for idx in 0..total {
        if let Some(val) = placed.remove(&idx) {
            out.push(val);
        } else if let Some(val) = kept.next() {
            out.push(val);
        }
    }
    Value::Array(out)
}
