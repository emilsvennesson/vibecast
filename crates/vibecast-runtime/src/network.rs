use crate::{worker, Session};
use reqwest::cookie::CookieStore;
use serde_json::{json, Value};
use vibecast_sdk::{
    AppContext, HeaderMap, HeaderName, HeaderValue, MediaResolveError, NetworkRequest,
};

pub(super) fn invalid() -> MediaResolveError {
    MediaResolveError::invalid_request("INVALID_NETWORK_CALLBACK")
}

pub(super) fn headers(input: &HeaderMap) -> Value {
    Value::Object(
        input
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "set-cookie" | "cookie"))
            .filter_map(|(k, v)| Some((k.to_string(), Value::String(v.to_str().ok()?.into()))))
            .collect(),
    )
}

pub(super) fn name(resource: vibecast_sdk::NetworkResource) -> &'static str {
    use vibecast_sdk::NetworkResource::*;
    match resource {
        Manifest => "manifest",
        Segment => "segment",
        Captions => "captions",
        License => "license",
    }
}

impl Session {
    pub(super) async fn prepare_request(
        &self,
        ctx: &AppContext,
        id: u64,
        resource: vibecast_sdk::NetworkResource,
        mut request: NetworkRequest,
    ) -> Result<NetworkRequest, MediaResolveError> {
        let kind = name(resource);
        let info = json!({"url":request.url,"headers":headers(&request.headers)});
        let (result, content) = self
            .0
            .call_bytes(
                ctx,
                json!({"type":"network","id":id,"resource":kind,"request":info}),
                request.content.take(),
            )
            .await
            .map_err(|_| invalid())?;
        request.content = content;
        let url = result["url"]
            .as_str()
            .and_then(worker::media_url)
            .ok_or_else(invalid)?;
        if resource == vibecast_sdk::NetworkResource::License
            && (url.scheme() != "https" || request.content.is_none())
        {
            return Err(invalid());
        }
        request.headers.clear();
        for (name, value) in result["headers"].as_object().ok_or_else(invalid)? {
            let name = HeaderName::try_from(name).map_err(|_| invalid())?;
            if matches!(
                name.as_str(),
                "host"
                    | "content-length"
                    | "cookie"
                    | "transfer-encoding"
                    | "connection"
                    | "proxy-authorization"
                    | "upgrade"
            ) {
                continue;
            }
            let value = HeaderValue::from_str(value.as_str().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            request.headers.insert(name, value);
        }
        if result["withCredentials"] == true {
            if let Some(cookie) = self.0.cookies.cookies(&url) {
                request.headers.insert(reqwest::header::COOKIE, cookie);
            }
        }
        if let Some(ms) = result["timeoutInterval"].as_u64().filter(|&ms| ms > 0) {
            request.timeout = Some(std::time::Duration::from_millis(ms.min(120_000)));
        }
        request.url = url.into();
        Ok(request)
    }
}
