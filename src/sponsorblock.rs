use serde_json::Value;
use std::time::Duration;

const ALL_CATEGORIES: &[&str] = &[
    "sponsor",
    "selfpromo",
    "interaction",
    "intro",
    "outro",
    "preview",
    "music_offtopic",
    "filler",
    "hook",
];

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Segment {
    pub start: f64,
    pub end: f64,
    pub title: String,
}

pub(crate) fn categories(value: &str) -> Vec<String> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("false") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for raw in value.split(',') {
        let part = raw.trim().to_lowercase();
        if part.is_empty() {
            continue;
        }
        if part == "all" {
            for category in ALL_CATEGORIES {
                if !out.iter().any(|c| c == category) {
                    out.push((*category).to_string());
                }
            }
            continue;
        }
        if let Some(excluded) = part.strip_prefix('-') {
            out.retain(|c| c != excluded);
            continue;
        }
        if !out.contains(&part) {
            out.push(part);
        }
    }
    out
}

pub(crate) async fn fetch_segments(video_id: &str, config: &str) -> Vec<Segment> {
    let cats = categories(config);
    if cats.is_empty() || video_id.is_empty() {
        return Vec::new();
    }
    let Ok(categories_json) = serde_json::to_string(&cats) else {
        return Vec::new();
    };
    let action_types = serde_json::to_string(&["skip", "poi", "chapter"]).unwrap_or_default();
    let request = crate::innertube::http_client()
        .get("https://sponsor.ajay.app/api/skipSegments")
        .query(&[
            ("videoID", video_id),
            ("categories", categories_json.as_str()),
            ("actionTypes", action_types.as_str()),
        ])
        .send();
    let resp = match tokio::time::timeout(Duration::from_secs(5), request).await {
        Ok(Ok(resp)) => resp,
        _ => return Vec::new(),
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(data) = resp.json::<Value>().await else {
        return Vec::new();
    };
    parse_segments(&data)
}

fn parse_segments(data: &Value) -> Vec<Segment> {
    let Some(items) = data.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let action = item
            .get("actionType")
            .and_then(Value::as_str)
            .unwrap_or("skip");
        if !matches!(action, "skip" | "poi" | "chapter") {
            continue;
        }
        let Some(span) = item.get("segment").and_then(Value::as_array) else {
            continue;
        };
        if span.len() != 2 {
            continue;
        }
        let Some(mut start) = span[0].as_f64() else {
            continue;
        };
        let Some(mut end) = span[1].as_f64() else {
            continue;
        };
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= 0.0 {
            continue;
        }
        if start <= 1.0 {
            start = 0.0;
        }
        if action == "poi" {
            end += 1.0;
        }
        if end <= start {
            continue;
        }
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let category = item
            .get("category")
            .and_then(Value::as_str)
            .unwrap_or("segment");
        let title = if description.is_empty() {
            category.replace('_', " ")
        } else {
            description.replace(['\r', '\n'], " ")
        };
        out.push(Segment { start, end, title });
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

pub(crate) fn chapters_metadata(segments: &[Segment]) -> String {
    let mut out = String::from(";FFMETADATA1\n");
    for segment in segments {
        let start = (segment.start * 1000.0).round() as u64;
        let end = (segment.end * 1000.0).round() as u64;
        if end <= start {
            continue;
        }
        out.push_str("[CHAPTER]\nTIMEBASE=1/1000\n");
        out.push_str(&format!(
            "START={start}\nEND={end}\ntitle={}\n",
            segment.title
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_categories_and_exclusions() {
        assert_eq!(categories("sponsor, intro"), vec!["sponsor", "intro"]);
        assert!(categories("").is_empty());
        assert!(categories("false").is_empty());
        let all = categories("all,-filler");
        assert!(all.contains(&"sponsor".to_string()));
        assert!(!all.contains(&"filler".to_string()));
    }

    #[test]
    fn parses_segments_and_builds_chapters() {
        let data = json!([
            {"actionType": "skip", "category": "sponsor", "segment": [0.2, 12.5]},
            {"actionType": "poi", "category": "poi_highlight", "segment": [30, 30]},
            {"actionType": "chapter", "category": "chapter", "segment": [40, 50], "description": "Intro"},
            {"actionType": "skip", "category": "sponsor", "segment": [0, 0]}
        ]);
        let segments = parse_segments(&data);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].start, 0.0);
        assert_eq!(segments[1].end, 31.0);
        assert_eq!(segments[2].title, "Intro");
        let meta = chapters_metadata(&segments);
        assert!(meta.starts_with(";FFMETADATA1\n"));
        assert!(meta.contains("START=0\nEND=12500\ntitle=sponsor"));
        assert!(meta.contains("START=40000\nEND=50000\ntitle=Intro"));
    }
}
