//! One mlua VM per plugin, bounded by a memory ceiling and a per-call clock.
//!
//! The plugin is a Luau table at plugin.luau. Each named hook is a function
//! that returns a verdict: nil to allow or pass on, or a table with exactly
//! one of allow, deny, rewrite, annotate or drop, built by the matching `ctx`
//! helper. `ctx.allow()` is the explicit allow verdict. Its `tools` table maps
//! each runnable's name, its key, to a table whose `run` function returns a
//! JSON-compatible value. Every input crossing the boundary is converted
//! under a depth and table-size ceiling.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use mlua::{Function, Lua, Table, Value as LuaValue, VmState};
use serde_json::Value;

use crate::api::{Invocation, Outcome};
use crate::require;

mod call;
mod capabilities;
mod clock;
mod deadline;
mod errors;
mod loading;
mod outcome;
#[cfg(test)]
mod tests;
mod values;

pub use capabilities::Capabilities;
pub use clock::Clock;
pub use errors::{EngineError, LimitCause, LoadCause};

use deadline::Deadline;
use loading::load_plugin;
use outcome::decode_outcome;
use values::{json_to_lua, lua_to_json};

// The supported floor for the VM, its sandbox globals, and plugin startup.
const MIN_MEMORY_BYTES: usize = 16 * 1024 * 1024;

/// The host's bounds for a single sandbox.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    memory_bytes: usize,
    call_deadline_ms: u64,
}

impl Limits {
    /// Set the Luau allocator ceiling and the budget in milliseconds for
    /// startup and each call.
    ///
    /// # Errors
    ///
    /// Returns a memory limit error for ceilings below the 16 MiB VM baseline.
    pub const fn new(memory_bytes: usize, call_deadline_ms: u64) -> Result<Self, EngineError> {
        if memory_bytes < MIN_MEMORY_BYTES {
            return Err(EngineError::Limit(LimitCause::Memory));
        }

        Ok(Self {
            memory_bytes,
            call_deadline_ms,
        })
    }
}

/// A single plugin VM with its own limits and capabilities.
#[derive(Debug)]
pub struct Sandbox {
    lua: Lua,
    plugin: Table,
    deadline: Arc<Deadline>,
    call_lock: Mutex<()>,
    call_deadline_ms: u64,
    capabilities: Capabilities,
}

impl Sandbox {
    /// Build a sandbox rooted at `folder` under the given bounds, timed by `clock`.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Load`] when the folder or entry module cannot be
    /// loaded, [`EngineError::Limit`] when startup exhausts a bound, and
    /// [`EngineError::InvalidResult`] when a capability uses a reserved name.
    pub fn new(
        folder: &Path,
        limits: Limits,
        capabilities: Capabilities,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, EngineError> {
        capabilities.validate()?;
        let lua = Lua::new();
        lua.set_memory_limit(limits.memory_bytes)?;
        let state = require::RequireState::new(folder)
            .map_err(|message| EngineError::Load(LoadCause::Message(message)))?;
        let loader = require::install(&lua, state)?;
        require::confine_global_require(&lua)?;
        lua.sandbox(true)?;

        let deadline = Arc::new(Deadline::with_clock(clock));
        let watchdog = Arc::clone(&deadline);
        lua.set_interrupt(move |_| {
            if watchdog.expired() {
                Err(mlua::Error::external(LimitCause::Deadline))
            } else {
                Ok(VmState::Continue)
            }
        });

        // A top-level loop must not hang startup either. The deadline is
        // armed around the entry chunk, then disarmed before the VM is shared.
        deadline.begin(limits.call_deadline_ms);
        let plugin = load_plugin(&loader);
        deadline.disarm();

        Ok(Self {
            lua,
            plugin: plugin?,
            deadline,
            call_lock: Mutex::new(()),
            call_deadline_ms: limits.call_deadline_ms,
            capabilities,
        })
    }

    /// Take the call lock, refusing to run after a caller panicked holding it.
    fn lock_call(&self) -> Result<MutexGuard<'_, ()>, EngineError> {
        self.call_lock.lock().map_err(|_| EngineError::Poisoned)
    }

    /// Run a named hook and decode its verdict within the smaller of the two deadlines.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Limit`] when the call exceeds its deadline or
    /// memory ceiling, [`EngineError::InvalidResult`] when the hook returns
    /// a malformed result, [`EngineError::Capability`] when a callback error
    /// reaches the host, and [`EngineError::Poisoned`] after a call panics.
    pub fn hook(&self, invocation: &Invocation, deadline_ms: u64) -> Result<Outcome, EngineError> {
        let _guard = self.lock_call()?;
        let cap_ms = deadline_ms.min(self.call_deadline_ms);
        self.deadline.begin(cap_ms);
        let outcome = self.run_hook(invocation);
        self.deadline.disarm();
        outcome
    }

    /// Run a named runnable and convert its result to JSON within the smaller deadline.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::UnknownTool`] when the `tools` table has no
    /// entry keyed by `name` or that entry has no `run` function,
    /// [`EngineError::Limit`] when the call is bounded,
    /// [`EngineError::InvalidResult`] when the `tools` table, the entry or
    /// its `run` is wrongly typed or the tool returns malformed content,
    /// [`EngineError::Capability`] when a callback error reaches the host,
    /// and [`EngineError::Poisoned`] after a call panics.
    pub fn run(&self, name: &str, input: &Value, deadline_ms: u64) -> Result<Value, EngineError> {
        let _guard = self.lock_call()?;
        self.deadline.begin(deadline_ms.min(self.call_deadline_ms));
        let result = self.run_runnable(name, input);
        self.deadline.disarm();
        result
    }

    fn run_hook(&self, invocation: &Invocation) -> Result<Outcome, EngineError> {
        let value = self.plugin.get::<LuaValue>(invocation.hook.as_str())?;

        match value {
            LuaValue::Nil => Ok(Outcome::Allow),
            LuaValue::Function(function) => {
                let payload = json_to_lua(&self.lua, &invocation.payload, 0)?;
                let result =
                    function.call::<LuaValue>((payload, self.ctx(&invocation.context)?))?;

                decode_outcome(result)
            }
            _ => Err(EngineError::InvalidResult("hook must be a function".into())),
        }
    }

    fn run_runnable(&self, name: &str, input: &Value) -> Result<Value, EngineError> {
        let run = self.find_runnable(name)?;
        let lua_input = json_to_lua(&self.lua, input, 0)?;
        let result = run.call::<LuaValue>((lua_input, self.ctx(&Value::Null)?))?;

        lua_to_json(result, 0)
    }

    /// Find the `run` function of the tool keyed by `name`, naming any
    /// wrongly typed step on the way.
    fn find_runnable(&self, name: &str) -> Result<Function, EngineError> {
        let unknown = || EngineError::UnknownTool(name.to_owned());

        let tools = match self.plugin.get::<LuaValue>("tools")? {
            LuaValue::Nil => return Err(unknown()),
            LuaValue::Table(tools) => tools,
            _ => return Err(EngineError::InvalidResult("tools must be a table".into())),
        };
        let definition = match tools.get::<LuaValue>(name)? {
            LuaValue::Nil => return Err(unknown()),
            LuaValue::Table(definition) => definition,
            _ => {
                return Err(EngineError::InvalidResult(format!(
                    "tool {name} must be a table"
                )));
            }
        };

        match definition.get::<LuaValue>("run")? {
            LuaValue::Nil => Err(unknown()),
            LuaValue::Function(run) => Ok(run),
            _ => Err(EngineError::InvalidResult(format!(
                "tool {name} run must be a function"
            ))),
        }
    }
}
