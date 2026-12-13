//! Shared grant checks and dispatch for component and separate-process guests.

use crate::plugin_api::{
    HookOutcome, PluginError, PluginRecord, PluginRegistration, PluginStore, CONTROL_EVENTS,
    OBSERVER_EVENTS,
};
use crate::plugin_package::decode_artifact;
use crate::subagents::Cancellation;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, OptLevel, Store, StoreLimits, StoreLimitsBuilder, UpdateDeadline};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

mod process;

wasmtime::component::bindgen!({
    path: "../../sdk/plugin-wit",
    world: "plugin",
});

const TIME_LIMIT: Duration = Duration::from_secs(3);
const FUEL: u64 = 500_000_000;
const MEMORY: usize = 64 * 1024 * 1024;
const FRAME_LIMIT: usize = 512 * 1024;
const VALUE_LIMIT: usize = 64 * 1024;
const SDK_LIMIT: usize = 512;
const MAX_CALLBACKS: usize = 64;

pub(crate) enum Invocation<'a> {
    Discover,
    Hook {
        event: &'a str,
        control: bool,
        input: &'a Value,
    },
    Call {
        name: &'a str,
        input: &'a Value,
    },
}

pub(crate) struct Report {
    pub outcome: HookOutcome,
    pub value: Value,
    pub writes: BTreeMap<String, Option<Value>>,
}

pub(crate) fn run(
    store: &PluginStore,
    record: &PluginRecord,
    action: Invocation<'_>,
    cancellation: Option<&Cancellation>,
    allow_http: bool,
) -> Result<Report, PluginError> {
    if !store.permits_runtime(record) {
        return Err(PluginError::Runtime(crate::platform::PHONE_REFUSAL.into()));
    }
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    if ACTIVE.fetch_add(1, Relaxed) >= 24 {
        ACTIVE.fetch_sub(1, Relaxed);
        return Err(runtime("too many plugin invocations in progress"));
    }
    struct Active;
    impl Drop for Active {
        fn drop(&mut self) {
            ACTIVE.fetch_sub(1, Relaxed);
        }
    }
    let _active = Active;
    let package = record
        .package
        .as_ref()
        .ok_or_else(|| runtime("no package"))?;
    let compiled = if package.runtime.is_process() {
        None
    } else {
        Some(cache_wasm(&package.artifact_sha256, || {
            decode_artifact(record).map(std::borrow::Cow::Owned)
        })?)
    };
    let deadline = Instant::now() + TIME_LIMIT;
    let mut sdk = Sdk {
        store: store.clone(),
        record: record.public_metadata(),
        deadline,
        cancellation: cancellation.cloned(),
        hooks: Vec::new(),
        tools: Vec::new(),
        writes: BTreeMap::new(),
        logs: Vec::new(),
        calls: 0,
        allow_http,
        registration_open: true,
    };
    type Handle<'a> = dyn FnMut(&mut Sdk, Option<(u32, &Value)>) -> Result<Value, PluginError> + 'a;
    fn invoke(
        sdk: &mut Sdk,
        action: Invocation<'_>,
        handle: &mut Handle<'_>,
    ) -> Result<Report, PluginError> {
        handle(sdk, None)?;
        sdk.registration_open = false;
        let mut outcome = HookOutcome::default();
        let mut value = Value::Null;
        match action {
            Invocation::Discover => {}
            Invocation::Hook {
                event,
                control,
                input,
            } => {
                let ids: Vec<u32> = sdk
                    .hooks
                    .iter()
                    .filter_map(|(name, before, id)| {
                        (name == event && *before == control).then_some(*id)
                    })
                    .collect();
                for id in ids {
                    let answer = handle(sdk, Some((id, input)))?;
                    outcome.handled += 1;
                    if control && answer["block"] == true {
                        outcome.blocked = Some(
                            answer["reason"]
                                .as_str()
                                .unwrap_or("blocked by plugin")
                                .into(),
                        );
                    }
                }
            }
            Invocation::Call { name, input } => {
                let id = sdk
                    .tools
                    .iter()
                    .find(|(reg, _)| reg.name == name)
                    .map(|(_, id)| *id)
                    .ok_or_else(|| runtime(format!("no granted registration '{name}'")))?;
                value = handle(sdk, Some((id, input)))?;
            }
        }
        sdk.check().map_err(runtime)?;
        outcome.logs = std::mem::take(&mut sdk.logs);
        outcome.registrations = sdk.tools.drain(..).map(|(reg, _)| reg).collect();
        Ok(Report {
            outcome,
            value,
            writes: std::mem::take(&mut sdk.writes),
        })
    }

    let Some(compiled) = compiled else {
        let mut process = process::Guest::start(record)?;
        let report = invoke(&mut sdk, action, &mut |state, call| {
            process.exchange(state, call)
        })?;
        process.finish(deadline, cancellation)?;
        return Ok(report);
    };
    let env = environment()?;
    let mut guest_store = Store::new(&env.engine, State::new(sdk));
    guest_store.limiter(|ctx| &mut ctx.limits);
    guest_store.set_fuel(FUEL).map_err(runtime)?;
    guest_store.set_epoch_deadline(1);
    guest_store.epoch_deadline_callback(|state| {
        state
            .data()
            .sdk
            .as_ref()
            .map_or(Ok(()), Sdk::check)
            .map_err(wasmtime::Error::msg)?;
        Ok(UpdateDeadline::Continue(1))
    });
    let guest = compiled.instantiate(&mut guest_store).map_err(runtime)?;
    let mut sdk = guest_store.data_mut().sdk.take().expect("plugin SDK state");
    invoke(&mut sdk, action, &mut |sdk, call| {
        // The binding functions borrow the same SDK from the one guest Store
        // for the duration of each Wasm call.
        guest_store.data_mut().sdk = Some(sdk.take());
        let result = match call {
            None => guest
                .call_setup(&mut guest_store)
                .map(|result| result.map(|()| "null".into())),
            Some((id, input)) => {
                let input = input.to_string();
                if input.len() > FRAME_LIMIT {
                    return Err(runtime("plugin input exceeds size limit"));
                }
                guest.call_handle(&mut guest_store, id, &input)
            }
        };
        *sdk = guest_store.data_mut().sdk.take().expect("plugin SDK state");
        let result = result.map_err(wasm_error)?.map_err(runtime)?;
        parse_output(&result)
    })
}

fn runtime(err: impl std::fmt::Display) -> PluginError {
    PluginError::Runtime(err.to_string().chars().take(512).collect())
}

fn wasm_error(err: wasmtime::Error) -> PluginError {
    if let Some(trap) = err.downcast_ref::<wasmtime::Trap>() {
        runtime(trap)
    } else {
        // Include the root cause: the outer error may only name a Wasm frame.
        runtime(format!("{err:#}"))
    }
}

fn parse_output(text: &str) -> Result<Value, PluginError> {
    if text.len() > FRAME_LIMIT {
        return Err(runtime("plugin result exceeds size limit"));
    }
    serde_json::from_str(text).map_err(|_| runtime("plugin returned invalid JSON"))
}

type Compiled = PluginPre<State>;

struct Environment {
    engine: Engine,
    linker: Linker<State>,
    components: Mutex<LruCache<Compiled>>,
}

fn environment() -> Result<&'static Environment, PluginError> {
    static ENV: OnceLock<Result<Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| {
        let mut config = Config::new();
        config
            .consume_fuel(true)
            .epoch_interruption(true)
            .cranelift_opt_level(OptLevel::None)
            .max_wasm_stack(2 * 1024 * 1024);
        let engine = Engine::new(&config).map_err(|e| e.to_string())?;
        let mut linker = Linker::new(&engine);
        Plugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|e| e.to_string())?;
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|e| e.to_string())?;
        // No guest can use a WASI sleep to block a controller thread outside
        // the epoch budget. Rust's preview-2 adapter links both calls.
        linker.allow_shadowing(true);
        let mut clock = linker
            .instance("wasi:clocks/monotonic-clock@0.2.12")
            .map_err(|e| e.to_string())?;
        for name in ["subscribe-duration", "subscribe-instant"] {
            clock
                .func_wrap(
                    name,
                    |_,
                     _: (u64,)|
                     -> wasmtime::Result<(
                        wasmtime::component::Resource<wasmtime_wasi::p2::DynPollable>,
                    )> {
                        Err(wasmtime::Error::msg(
                            "WASI sleep is not available to plugins",
                        ))
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        linker.allow_shadowing(false);
        let ticker = engine.clone();
        std::thread::Builder::new()
            .name("entropy-plugin-epoch".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(20));
                ticker.increment_epoch();
            })
            .map_err(|e| e.to_string())?;
        Ok(Environment {
            engine,
            linker,
            components: Mutex::new(LruCache::new()),
        })
    })
    .as_ref()
    .map_err(runtime)
}

/// Most compiled components kept for reuse. A hot plugin stays cached while
/// a rotating tail of one-shot digests cycles through the bounded slots.
const COMPILE_CACHE_LIMIT: usize = 8;

/// Eight slots, oldest first. A hit moves the entry without copying its key.
struct LruCache<V> {
    entries: VecDeque<(String, V)>,
}

impl<V> LruCache<V> {
    fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(COMPILE_CACHE_LIMIT),
        }
    }

    fn get(&mut self, key: &str) -> Option<V>
    where
        V: Clone,
    {
        let at = self.entries.iter().position(|(digest, _)| digest == key)?;
        let entry = self.entries.remove(at)?;
        let value = entry.1.clone();
        self.entries.push_back(entry);
        Some(value)
    }

    fn insert(&mut self, key: String, value: V) {
        // Called only after a miss while the same cache lock is held.
        if self.entries.len() == COMPILE_CACHE_LIMIT {
            self.entries.pop_front();
        }
        self.entries.push_back((key, value));
    }
}

fn compile(env: &Environment, bytes: &[u8]) -> Result<Compiled, PluginError> {
    let component = Component::new(&env.engine, bytes).map_err(wasm_error)?;
    for (name, _) in component.component_type().imports(&env.engine) {
        if name != "entropy:plugin/sdk@1.0.0"
            && !["wasi:io/", "wasi:clocks/monotonic-clock@", "wasi:cli/"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        {
            return Err(runtime(format!("plugin import is not available: {name}")));
        }
    }
    let instance = env.linker.instantiate_pre(&component).map_err(wasm_error)?;
    PluginPre::new(instance).map_err(wasm_error)
}

pub(crate) fn validate_wasm(digest: &str, bytes: &[u8]) -> Result<(), PluginError> {
    cache_wasm(digest, || Ok(std::borrow::Cow::Borrowed(bytes))).map(|_| ())
}

fn cache_wasm<'a>(
    digest: &str,
    load: impl FnOnce() -> Result<std::borrow::Cow<'a, [u8]>, PluginError>,
) -> Result<Compiled, PluginError> {
    let env = environment()?;
    let mut cache = env.components.lock().map_err(runtime)?;
    if let Some(compiled) = cache.get(digest) {
        return Ok(compiled);
    }
    let compiled = compile(env, &load()?)?;
    cache.insert(digest.to_string(), compiled.clone());
    Ok(compiled)
}

struct State {
    sdk: Option<Sdk>,
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
}

impl State {
    fn new(sdk: Sdk) -> Self {
        let wasi = WasiCtx::builder()
            .allow_tcp(false)
            .allow_udp(false)
            .allow_ip_name_lookup(false)
            .max_random_size(64 * 1024)
            .build();
        let limits = StoreLimitsBuilder::new()
            .memory_size(MEMORY)
            .table_elements(65_536)
            .instances(32)
            .memories(1)
            .tables(8)
            .trap_on_grow_failure(true)
            .build();
        let mut table = ResourceTable::new();
        table.set_max_capacity(256);
        Self {
            sdk: Some(sdk),
            wasi,
            table,
            limits,
        }
    }

    fn sdk(&mut self) -> &mut Sdk {
        self.sdk
            .as_mut()
            .expect("SDK is installed during guest execution")
    }
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

struct Sdk {
    store: PluginStore,
    record: PluginRecord,
    deadline: Instant,
    cancellation: Option<Cancellation>,
    hooks: Vec<(String, bool, u32)>,
    tools: Vec<(PluginRegistration, u32)>,
    writes: BTreeMap<String, Option<Value>>,
    logs: Vec<String>,
    calls: usize,
    allow_http: bool,
    registration_open: bool,
}

impl Sdk {
    fn take(&mut self) -> Self {
        // Move the operation's state into the Wasmtime Store. Its metadata
        // contains neither an artifact nor panel contents.
        let mut empty = Self {
            store: self.store.clone(),
            record: self.record.clone(),
            deadline: self.deadline,
            cancellation: self.cancellation.clone(),
            hooks: Vec::new(),
            tools: Vec::new(),
            writes: BTreeMap::new(),
            logs: Vec::new(),
            calls: 0,
            allow_http: false,
            registration_open: false,
        };
        std::mem::swap(&mut empty, self);
        empty
    }

    fn check(&self) -> Result<(), String> {
        if let Some(reason) = self.cancellation.as_ref().and_then(Cancellation::reason) {
            return Err(reason.into());
        }
        if Instant::now() >= self.deadline {
            return Err("plugin timed out".into());
        }
        Ok(())
    }

    fn step(&mut self, capability: Option<&str>) -> Result<(), String> {
        self.check()?;
        self.calls += 1;
        if self.calls > SDK_LIMIT {
            return Err("plugin SDK call limit exceeded".into());
        }
        if let Some(cap) = capability {
            if !self
                .record
                .manifest
                .capabilities
                .iter()
                .any(|grant| grant == cap)
            {
                return Err(format!("capability {cap} is not granted"));
            }
        }
        Ok(())
    }

    fn register_hook(&mut self, event: String, handler: u32, control: bool) -> Result<(), String> {
        let (cap, allowed) = if control {
            ("hooks:control", CONTROL_EVENTS)
        } else {
            ("hooks:observe", OBSERVER_EVENTS)
        };
        self.step(Some(cap))?;
        if !self.registration_open
            || self.hooks.len() >= MAX_CALLBACKS
            || !allowed.contains(&event.as_str())
        {
            return Err("invalid hook registration".into());
        }
        self.hooks.push((event, control, handler));
        Ok(())
    }

    fn register_tool(&mut self, spec: entropy::plugin::sdk::Tool) -> Result<(), String> {
        let cap = match spec.kind.as_str() {
            "tool" => "tools",
            "command" => "commands",
            _ => return Err("unknown registration kind".into()),
        };
        self.step(Some(cap))?;
        if !self.registration_open
            || self.tools.len() >= MAX_CALLBACKS
            || spec.name.is_empty()
            || spec.name.len() > 48
            || !spec
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || spec.description.len() > 1024
            || spec.schema_json.len() > 8192
            || self.tools.iter().any(|(t, _)| t.name == spec.name)
        {
            return Err("invalid or duplicate tool registration".into());
        }
        let schema: Value =
            serde_json::from_str(&spec.schema_json).map_err(|_| "invalid tool schema JSON")?;
        if schema["type"] != "object" {
            return Err("tool schema must be an object schema".into());
        }
        self.tools.push((
            PluginRegistration {
                plugin_id: self.record.manifest.id.clone(),
                kind: spec.kind,
                name: spec.name,
                description: spec.description,
                schema,
            },
            spec.handler,
        ));
        Ok(())
    }

    fn get(&mut self, key: &str) -> Result<Option<String>, String> {
        self.step(Some("storage"))?;
        check_key(key)?;
        let value = match self.writes.get(key) {
            Some(value) => value.clone(),
            None => self
                .store
                .storage_get(&self.record.manifest.id, &self.record.scope(), key)
                .map_err(|err| err.to_string())?,
        };
        Ok(value.map(|value| value.to_string()))
    }

    fn write(&mut self, key: String, value: Option<String>) -> Result<(), String> {
        self.step(Some("storage"))?;
        check_key(&key)?;
        let value = value
            .map(|text| {
                if text.len() > VALUE_LIMIT {
                    return Err("storage value exceeds size limit");
                }
                serde_json::from_str(&text).map_err(|_| "invalid storage JSON")
            })
            .transpose()?;
        if self.writes.len() >= MAX_CALLBACKS && !self.writes.contains_key(&key) {
            return Err("too many storage keys written in this invocation".into());
        }
        self.writes.insert(key, value);
        Ok(())
    }

    fn http(
        &mut self,
        url: &str,
        headers: Vec<(String, String)>,
        timeout: u8,
    ) -> Result<(u16, String), String> {
        self.step(Some("http:fetch"))?;
        if !self.allow_http {
            return Err("HTTP is not allowed in this invocation".into());
        }
        crate::web_fetch::plugin_get(
            url,
            headers,
            self.deadline
                .min(Instant::now() + Duration::from_secs(u64::from(timeout.clamp(1, 30)))),
            self.cancellation.as_ref(),
            None,
        )
    }

    fn log(&mut self, message: String) -> Result<(), String> {
        self.step(None)?;
        if self.logs.len() >= 64 || message.len() > 4096 {
            return Err("plugin logs exceed size limit".into());
        }
        self.logs.push(message);
        Ok(())
    }
}

pub(crate) fn check_key(key: &str) -> Result<(), String> {
    if key.is_empty() || key.len() > 256 {
        Err("invalid storage key".into())
    } else {
        Ok(())
    }
}

pub(crate) fn meta(record: &PluginRecord) -> Value {
    json!({"id": record.manifest.id, "name": record.manifest.name, "version": record.manifest.version})
}

impl entropy::plugin::sdk::Host for State {
    fn on(&mut self, event: String, handler: u32) -> Result<(), String> {
        self.sdk().register_hook(event, handler, false)
    }
    fn before(&mut self, event: String, handler: u32) -> Result<(), String> {
        self.sdk().register_hook(event, handler, true)
    }
    fn register(&mut self, spec: entropy::plugin::sdk::Tool) -> Result<(), String> {
        self.sdk().register_tool(spec)
    }
    fn storage_get(&mut self, key: String) -> Result<Option<String>, String> {
        self.sdk().get(&key)
    }
    fn storage_set(&mut self, key: String, value_json: String) -> Result<(), String> {
        self.sdk().write(key, Some(value_json))
    }
    fn storage_remove(&mut self, key: String) -> Result<(), String> {
        self.sdk().write(key, None)
    }
    fn http(
        &mut self,
        url: String,
        headers: Vec<entropy::plugin::sdk::Header>,
        timeout_seconds: u8,
    ) -> Result<entropy::plugin::sdk::Response, String> {
        let (status, body) = self.sdk().http(
            &url,
            headers.into_iter().map(|h| (h.name, h.value)).collect(),
            timeout_seconds,
        )?;
        Ok(entropy::plugin::sdk::Response { status, body })
    }
    fn config(&mut self) -> String {
        self.sdk().record.config.to_string()
    }
    fn meta(&mut self) -> String {
        meta(&self.sdk().record).to_string()
    }
    fn grants(&mut self) -> Vec<String> {
        self.sdk().record.manifest.capabilities.clone()
    }
    fn log(&mut self, message: String) -> Result<(), String> {
        self.sdk().log(message)
    }
}

#[cfg(test)]
mod tests {
    use super::{LruCache, COMPILE_CACHE_LIMIT};
    use std::collections::HashMap;
    use wasmtime::component::Component;

    // Run each policy in a separate process to compare peak RSS. Compile a
    // small component containing a core function that returns the tail ID.
    fn churn(clear_all: bool) -> usize {
        let engine = &super::environment().unwrap().engine;
        let mut old = HashMap::new();
        let mut cache = LruCache::new();
        let mut compiles = 0;
        for tail in 1..=60u8 {
            for id in [0, tail] {
                let key = format!("{id:064x}");
                if if clear_all {
                    old.contains_key(&key)
                } else {
                    cache.get(&key).is_some()
                } {
                    continue;
                }
                let mut bytes = b"\0asm\x0d\0\x01\0\x01\x1b\0asm\x01\0\0\0\x01\x05\x01\x60\0\x01\x7f\x03\x02\x01\0\x0a\x06\x01\x04\0\x41".to_vec();
                bytes.extend([id, 0x0b]);
                let component = Component::new(engine, bytes).unwrap();
                compiles += 1;
                if clear_all {
                    if old.len() == COMPILE_CACHE_LIMIT {
                        old.clear();
                    }
                    old.insert(key, component);
                } else {
                    cache.insert(key, component);
                    assert!(cache.entries.len() <= COMPILE_CACHE_LIMIT);
                }
            }
        }
        compiles
    }

    #[test]
    fn hot_plugin_survives_rotating_tail() {
        assert_eq!(churn(false), 61);
    }

    #[test]
    fn clear_at_limit_churn_baseline() {
        assert_eq!(churn(true), 69);
    }
}
