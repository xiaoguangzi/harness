//! Token counts added up over a conversation, for `/usage`.

use std::sync::Mutex;

use crate::llm::Usage;

/// The tokens a conversation and the subagents it started used, per
/// model. Shared between them, and kept across `/clear` and `/resume`.
#[derive(Default)]
pub struct UsageLog {
    models: Mutex<Vec<(String, Totals)>>,
}

/// What the requests to one model used.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Totals {
    /// Requests counted, including attempts that broke off partway.
    pub requests: u64,
    pub usage: Usage,
    /// Images sent, split into the user's own uploads and tool previews.
    pub user_images: u64,
    pub tool_images: u64,
    /// Base64 media bytes sent in the latest attempt of each request.
    pub media_bytes: u64,
    /// Request body bytes sent, retries included: the cumulative transfer.
    pub wire_bytes: u64,
}

fn entry<'a>(models: &'a mut Vec<(String, Totals)>, model: &str) -> &'a mut Totals {
    let index = match models.iter().position(|(m, _)| m == model) {
        Some(i) => i,
        None => {
            models.push((model.to_string(), Totals::default()));
            models.len() - 1
        }
    };
    &mut models[index].1
}

impl UsageLog {
    /// Adds one request to `model`'s totals.
    pub fn record(&self, model: &str, usage: &Usage) {
        let mut models = self.models.lock().unwrap();
        let totals = entry(&mut models, model);
        totals.requests += 1;
        totals.usage.input_tokens += usage.input_tokens;
        totals.usage.cache_read_tokens += usage.cache_read_tokens;
        totals.usage.cache_write_tokens += usage.cache_write_tokens;
        totals.usage.output_tokens += usage.output_tokens;
    }

    /// Adds the media a request carried and the bytes it put on the wire.
    /// Token counts stay in [`Usage`]; this is the media and transfer side.
    pub fn record_transfer(
        &self,
        model: &str,
        user_images: u64,
        tool_images: u64,
        media_bytes: u64,
        wire_bytes: u64,
    ) {
        let mut models = self.models.lock().unwrap();
        let totals = entry(&mut models, model);
        totals.user_images += user_images;
        totals.tool_images += tool_images;
        totals.media_bytes += media_bytes;
        totals.wire_bytes += wire_bytes;
    }

    /// Each model's totals, in the order they were first used.
    pub fn models(&self) -> Vec<(String, Totals)> {
        self.models.lock().unwrap().clone()
    }
}
