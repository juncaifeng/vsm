//! 媒体代理：把上游图片/视频经 S 端回源后再发给 C 端。
//!
//! 存在的理由（见 docs/ARCHITECTURE.md）：C 端不直连任何目标站点域名，否则 CDN 日志里
//! 会看到同一个账号的资源被多个 IP 拉取。所有媒体都必须走这里。
//!
//! 两个安全点：
//! - 鉴权放 query（`?token=`），因为 Rune 的 media 元素发不了自定义 header。
//! - 上游主机必须命中白名单，否则这个接口就是开放代理（SSRF）。

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::header::RANGE;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode};
use serde::Deserialize;

use crate::AppState;

#[derive(Deserialize)]
pub(crate) struct MediaQuery {
    url: String,
    token: Option<String>,
}

/// 需要透传给播放器的响应头。
const PASS_HEADERS: [&str; 7] = [
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "etag",
    "last-modified",
    "cache-control",
];

/// 主机精确等于后缀，或是它的子域。防止形似域名绕过白名单。
fn host_allowed(host: &str, allow: &[String]) -> bool {
    allow
        .iter()
        .any(|suffix| host == suffix.as_str() || host.ends_with(&format!(".{suffix}")))
}

pub(crate) async fn handle(
    State(state): State<AppState>,
    Query(q): Query<MediaQuery>,
    headers: HeaderMap,
) -> Result<Response<Body>, (StatusCode, String)> {
    if let Some(expected) = &state.media_token {
        if q.token.as_deref() != Some(expected.as_str()) {
            return Err((StatusCode::UNAUTHORIZED, "bad token".to_string()));
        }
    }

    let url: reqwest::Url = q
        .url
        .parse()
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("bad url: {e}")))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err((StatusCode::BAD_REQUEST, "only http/https".to_string()));
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if !host_allowed(&host, &state.media_allow) {
        return Err((StatusCode::FORBIDDEN, format!("host not allowed: {host}")));
    }

    // 只透传 Range，不把 C 端的 Cookie/Authorization 之类带给上游。
    let mut req = state.http.get(url);
    if let Some(range) = headers.get(RANGE) {
        req = req.header(RANGE, range);
    }
    let upstream = req
        .send()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, format!("upstream error: {e}")))?;

    // 流式转发，不缓冲整个文件；上游状态码原样回传，方便定位鉴权/过期问题。
    let status = upstream.status();
    let upstream_headers = upstream.headers().clone();
    let mut resp = Response::builder()
        .status(status)
        .body(Body::from_stream(upstream.bytes_stream()))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    for name in PASS_HEADERS {
        if let Some(v) = upstream_headers.get(name) {
            resp.headers_mut()
                .insert(HeaderName::from_static(name), v.clone());
        }
    }
    resp.headers_mut().insert(
        HeaderName::from_static("access-control-allow-origin"),
        HeaderValue::from_static("*"),
    );
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::host_allowed;

    #[test]
    fn allowlist_matches_suffix_but_not_lookalikes() {
        let allow = vec!["example.com".to_string()];
        assert!(host_allowed("example.com", &allow));
        assert!(host_allowed("cdn.example.com", &allow));
        assert!(!host_allowed("evilexample.com", &allow));
        assert!(!host_allowed("example.com.evil.com", &allow));
    }
}
