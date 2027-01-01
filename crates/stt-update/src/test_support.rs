use std::collections::HashMap;

use crate::Fetcher;
use stt_platform::{HttpError, HttpResponse};

#[derive(Default)]
pub(crate) struct FakeFetcher {
    responses: HashMap<String, HttpResponse>,
}

impl FakeFetcher {
    pub(crate) fn new(responses: impl Into<HashMap<String, HttpResponse>>) -> Self {
        Self {
            responses: responses.into(),
        }
    }
}

impl Fetcher for FakeFetcher {
    fn get(&self, url: &str, _max: usize) -> Result<HttpResponse, HttpError> {
        self.responses
            .get(url)
            .cloned()
            .ok_or(HttpError::InvalidUrl("missing fake response"))
    }
}

pub(crate) fn ok(body: &[u8]) -> HttpResponse {
    HttpResponse {
        status: 200,
        body: body.to_vec(),
        location: None,
    }
}

pub(crate) fn redirect(location: &str) -> HttpResponse {
    HttpResponse {
        status: 302,
        body: vec![],
        location: Some(location.to_owned()),
    }
}
