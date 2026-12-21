//! `-v`: vuelca cada orden enviada, sea cual sea el transporte.

use super::{Confirm, LinkState, TEvent, Trace, Transport};
use crate::error::Result;
use std::sync::Arc;
use std::time::Duration;

pub struct EchoTransport {
    pub inner: Box<dyn Transport>,
    pub echo: Box<dyn Fn(&str) + Send>,
}

impl Transport for EchoTransport {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn send(&mut self, line: &str, wait: bool) -> Result<Option<String>> {
        (self.echo)(line);
        self.inner.send(line, wait)
    }
    fn flush(&mut self) -> Result<()> {
        self.inner.flush()
    }
    fn confirm(&mut self) -> Result<Confirm> {
        self.inner.confirm()
    }
    fn annotate(&mut self, what: &str) {
        self.inner.annotate(what)
    }
    fn poll_error(&mut self) -> Result<()> {
        self.inner.poll_error()
    }
    fn close(&mut self) -> Result<()> {
        self.inner.close()
    }
    fn trace(&self) -> Option<Arc<Trace>> {
        self.inner.trace()
    }
    fn poll_events(&mut self) -> Vec<TEvent> {
        self.inner.poll_events()
    }
    fn self_healing(&self) -> bool {
        self.inner.self_healing()
    }
    fn link_state(&self) -> Option<LinkState> {
        self.inner.link_state()
    }
    fn ping(&mut self) -> Result<Duration> {
        self.inner.ping()
    }
    fn ping_nowait(&mut self) -> Result<()> {
        self.inner.ping_nowait()
    }
}
