use super::*;

#[derive(Default)]
pub(crate) struct CardStreams(Mutex<HashMap<String, Arc<CardStream>>>);

#[derive(Default)]
pub(crate) struct PhoneRuns(Mutex<(bool, usize)>);

pub(crate) struct PhoneRun<'a>(&'a PhoneRuns);

impl PhoneRuns {
    pub(crate) fn accepts(&self) -> bool {
        self.0.lock().expect("local card runs").0
    }

    pub(crate) fn activity(&self, accepting: Option<bool>) -> usize {
        let mut state = self.0.lock().expect("local card runs");
        if let Some(accepting) = accepting {
            state.0 = accepting;
        }
        state.1
    }

    pub(crate) fn start(&self) -> Result<PhoneRun<'_>, String> {
        let mut state = self.0.lock().expect("local card runs");
        if !state.0 {
            return Err("Open Entropy to start a local card run.".into());
        }
        state.1 += 1;
        Ok(PhoneRun(self))
    }
}

impl Drop for PhoneRun<'_> {
    fn drop(&mut self) {
        self.0 .0.lock().expect("local card runs").1 -= 1;
    }
}

pub(super) struct CardStreamRun<'a> {
    pub(super) hub: &'a CardStreams,
    pub(super) card: &'a str,
    pub(super) stream: Arc<CardStream>,
}

impl CardStreams {
    pub(super) fn start<'a>(&'a self, card: &'a str) -> Option<CardStreamRun<'a>> {
        let mut streams = self.0.lock().ok()?;
        if streams.contains_key(card) {
            return None;
        }
        let stream = Arc::new(CardStream::default());
        streams.insert(card.to_string(), stream.clone());
        Some(CardStreamRun {
            hub: self,
            card,
            stream,
        })
    }

    pub(crate) fn active(&self, card: &str) -> Option<Arc<CardStream>> {
        self.0.lock().ok()?.get(card).cloned()
    }
}

impl Drop for CardStreamRun<'_> {
    fn drop(&mut self) {
        if let Ok(mut streams) = self.hub.0.lock() {
            streams.remove(self.card);
        }
        self.stream
            .finish("error", &json!("The card run ended without a result."));
    }
}

#[derive(Default)]
pub(crate) struct CardStream {
    pub(super) state: Mutex<CardFrames>,
    pub(super) changed: Condvar,
}

#[derive(Default)]
pub(super) struct CardFrames {
    pub(super) session: Option<Arc<str>>,
    pub(super) live_session: Option<String>,
    pub(super) stop_requested: bool,
    pub(super) frames: VecDeque<Arc<str>>,
    pub(super) first: usize,
    pub(super) bytes: usize,
    pub(super) closed: bool,
}

impl CardStream {
    pub(super) fn bind_session(&self, id: &str) -> Result<bool, String> {
        let mut state = self.state.lock().map_err(|error| error.to_string())?;
        state.live_session = Some(id.into());
        Ok(state.stop_requested)
    }

    pub(crate) fn request_stop(&self) -> Result<Option<String>, String> {
        let mut state = self.state.lock().map_err(|error| error.to_string())?;
        state.stop_requested = true;
        Ok(state.live_session.clone())
    }

    pub(crate) fn event(&self, event: ChatEvent) {
        let session = matches!(event, ChatEvent::SessionStarted { .. });
        self.push(event.sse_frame().into(), session, false);
    }

    pub(super) fn finish(&self, kind: &str, data: &Value) {
        self.push(
            format!("event: {kind}\ndata: {data}\n\n").into(),
            false,
            true,
        );
    }

    pub(super) fn push(&self, frame: Arc<str>, session: bool, close: bool) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.closed {
            return;
        }
        if session {
            state.session = Some(frame);
        } else {
            state.bytes += frame.len();
            state.frames.push_back(frame);
            while state.frames.len() > 1
                && (state.bytes > 2 * 1024 * 1024 || state.frames.len() > 4096)
            {
                state.bytes -= state.frames.pop_front().unwrap().len();
                state.first += 1;
            }
        }
        state.closed = close;
        self.changed.notify_all();
    }

    /// Replay retained events, then follow the running card. A slow or
    /// disconnected observer never blocks the agent and cannot restart it.
    pub(crate) fn watch(&self, emit: &mut dyn FnMut(&str) -> bool) {
        let (mut next, mut session_sent) = (0, false);
        loop {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if (!session_sent && state.session.is_some()) || next < state.first + state.frames.len()
            {
                let session = (!session_sent).then(|| state.session.clone()).flatten();
                session_sent |= session.is_some();
                let skipped = next < state.first;
                let frames = state
                    .frames
                    .iter()
                    .skip(next.saturating_sub(state.first))
                    .cloned()
                    .collect::<Vec<_>>();
                next = state.first + state.frames.len();
                drop(state);
                if let Some(frame) = session {
                    if !emit(&frame) {
                        return;
                    }
                }
                if skipped && !emit("event: history_gap\ndata: null\n\n") {
                    return;
                }
                if !frames.iter().all(|frame| emit(frame)) {
                    return;
                }
                continue;
            }
            if state.closed {
                return;
            }
            let Ok((guard, elapsed)) = self.changed.wait_timeout(state, Duration::from_secs(10))
            else {
                return;
            };
            state = guard;
            drop(state);
            if elapsed.timed_out() && !emit(": keepalive\n\n") {
                return;
            }
        }
    }
}
