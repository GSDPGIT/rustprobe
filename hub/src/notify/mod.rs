//! Alert delivery channels, templates, rate-limited dispatcher, and periodic sweeps.

mod channels;
mod dispatch;
mod sweep;

pub(crate) use channels::{
    create_channel, delete_channel, list_channels, setting_error, settings, stored,
    unpin_default_text, update_channel,
};
pub(crate) use dispatch::{
    clear_logs, deliver, digest_test, emit, fanout_incident, list_logs, push_transition, retry_log, send,
    signed_in, test, test_channel, Note, QUEUE,
};
pub(crate) use sweep::{expiry_digest, fleet_digest, group_allowed, renewed, watch};
