//! Scripts / macros / triggers: output pattern matching with automatic actions.
//!
//! A `Trigger` watches terminal output bytes for a regex pattern; on match it can
//! automatically send input to the PTY (e.g. answer a password prompt) and/or raise a
//! toast notification. This is the core of Xshell-style “triggers” and “scripts”.

use regex::Regex;

/// A single trigger rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trigger {
    /// Human-readable name.
    pub name: String,
    /// Regular expression matched against terminal output text.
    pub pattern: String,
    /// If true, the trigger is currently enabled.
    pub enabled: bool,
    /// Automatically send this text to the PTY when the pattern matches.
    pub auto_send: Option<String>,
    /// Whether to append a newline after auto_send.
    pub auto_send_newline: bool,
    /// Show a toast notification when matched.
    pub notify: bool,
    /// Maximum number of times this trigger may fire (None = unlimited).
    pub max_hits: Option<u32>,
    /// Number of times this trigger has fired so far.
    pub hits: u32,
}

impl Default for Trigger {
    fn default() -> Self {
        Self {
            name: String::new(),
            pattern: String::new(),
            enabled: false,
            auto_send: None,
            auto_send_newline: true,
            notify: true,
            max_hits: None,
            hits: 0,
        }
    }
}

/// Result of running triggers against a chunk of output text.
#[derive(Clone, Debug, Default)]
pub struct TriggerResult {
    /// Bytes to send back to the PTY (aggregated from all matching triggers).
    pub send_input: Vec<u8>,
    /// Notification messages to show as toasts.
    pub notifications: Vec<String>,
}

/// Compiled trigger matcher with hit counting.
#[derive(Clone, Debug)]
pub struct CompiledTrigger {
    pub trigger: Trigger,
    regex: Regex,
}

impl CompiledTrigger {
    pub fn new(trigger: Trigger) -> Result<Self, String> {
        let regex = Regex::new(&trigger.pattern)
            .map_err(|e| format!("invalid regex '{}': {}", trigger.pattern, e))?;
        Ok(Self { regex, trigger })
    }

    /// Returns true if this trigger can still fire (has not exceeded max_hits).
    pub fn can_fire(&self) -> bool {
        self.trigger.enabled
            && self
                .trigger
                .max_hits
                .map(|m| self.trigger.hits < m)
                .unwrap_or(true)
    }

    /// Runs the trigger against `text`. Returns any auto-send / notification actions.
    /// Increments hit count on match.
    pub fn test(&mut self, text: &str) -> TriggerResult {
        let mut result = TriggerResult::default();
        if !self.can_fire() {
            return result;
        }
        if self.regex.is_match(text) {
            self.trigger.hits = self.trigger.hits.saturating_add(1);
            if let Some(send) = &self.trigger.auto_send {
                let mut bytes = send.as_bytes().to_vec();
                if self.trigger.auto_send_newline {
                    bytes.push(b'\r');
                }
                result.send_input = bytes;
            }
            if self.trigger.notify {
                result
                    .notifications
                    .push(format!("触发器命中：{}", self.trigger.name));
            }
        }
        result
    }
}

/// Trigger engine: holds compiled triggers for a tab/session and scans output text.
#[derive(Clone, Debug, Default)]
pub struct TriggerEngine {
    triggers: Vec<CompiledTrigger>,
    /// Last scanned snapshot; avoids re-firing when poll runs with unchanged screen text.
    last_scanned: Option<String>,
}

impl TriggerEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.triggers.is_empty()
    }

    /// Adds a trigger (compiles its regex).
    pub fn add(&mut self, trigger: Trigger) -> Result<(), String> {
        let compiled = CompiledTrigger::new(trigger)?;
        self.triggers.push(compiled);
        Ok(())
    }

    /// Removes a trigger by index.
    pub fn remove(&mut self, index: usize) -> Option<CompiledTrigger> {
        if index < self.triggers.len() {
            Some(self.triggers.remove(index))
        } else {
            None
        }
    }

    /// Enables/disables a trigger by index.
    pub fn set_enabled(&mut self, index: usize, enabled: bool) {
        if let Some(t) = self.triggers.get_mut(index) {
            t.trigger.enabled = enabled;
        }
    }

    /// Returns all triggers (for UI display).
    pub fn triggers(&self) -> Vec<Trigger> {
        self.triggers.iter().map(|t| t.trigger.clone()).collect()
    }

    /// Scans output text against all triggers. Returns aggregated actions.
    pub fn scan(&mut self, text: &str) -> TriggerResult {
        let mut result = TriggerResult::default();
        if self.triggers.is_empty() || self.last_scanned.as_deref() == Some(text) {
            return result;
        }
        self.last_scanned = Some(text.to_string());
        for t in &mut self.triggers {
            let r = t.test(text);
            if !r.send_input.is_empty() {
                result.send_input.extend_from_slice(&r.send_input);
            }
            result.notifications.extend(r.notifications);
        }
        result
    }

    /// Clears all trigger hit counters.
    pub fn reset_hits(&mut self) {
        for t in &mut self.triggers {
            t.trigger.hits = 0;
        }
        self.last_scanned = None;
    }
}

/// Macro: a named sequence of keystrokes that can be replayed into a tab.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Macro {
    pub name: String,
    /// Keystroke sequence as raw bytes (e.g. "ls\r").
    pub bytes: Vec<u8>,
    /// Delay in milliseconds between keystroke groups (reserved for future use).
    pub delay_ms: u32,
}

/// Script: a sequence of macros executed in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Script {
    pub name: String,
    pub macros: Vec<Macro>,
    /// If true, the script loops indefinitely.
    pub loop_forever: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_match_and_send() {
        let mut engine = TriggerEngine::new();
        engine
            .add(Trigger {
                name: "password prompt".to_string(),
                pattern: r"(?i)password:".to_string(),
                enabled: true,
                auto_send: Some("s3cr3t".to_string()),
                auto_send_newline: true,
                notify: true,
                max_hits: None,
                hits: 0,
            })
            .unwrap();

        let result = engine.scan("login: admin\r\nPassword: ");
        assert_eq!(String::from_utf8_lossy(&result.send_input), "s3cr3t\r");
        assert_eq!(result.notifications.len(), 1);
        assert_eq!(engine.triggers()[0].hits, 1);

        // Polling with unchanged screen text must not re-fire the trigger.
        let again = engine.scan("login: admin\r\nPassword: ");
        assert!(again.send_input.is_empty());
        assert_eq!(engine.triggers()[0].hits, 1);
    }

    #[test]
    fn trigger_max_hits() {
        let mut engine = TriggerEngine::new();
        engine
            .add(Trigger {
                name: "one-shot".to_string(),
                pattern: "hello".to_string(),
                enabled: true,
                auto_send: Some("hi".to_string()),
                auto_send_newline: false,
                notify: false,
                max_hits: Some(1),
                hits: 0,
            })
            .unwrap();

        let r1 = engine.scan("hello world");
        assert_eq!(r1.send_input, b"hi");
        assert_eq!(engine.triggers()[0].hits, 1);

        let r2 = engine.scan("hello again");
        assert!(r2.send_input.is_empty());
        assert_eq!(engine.triggers()[0].hits, 1);
    }

    #[test]
    fn trigger_disabled() {
        let mut engine = TriggerEngine::new();
        engine
            .add(Trigger {
                name: "off".to_string(),
                pattern: "x".to_string(),
                enabled: false,
                auto_send: Some("y".to_string()),
                auto_send_newline: false,
                notify: false,
                max_hits: None,
                hits: 0,
            })
            .unwrap();
        let r = engine.scan("x");
        assert!(r.send_input.is_empty());
    }

    #[test]
    fn invalid_regex_rejected() {
        let mut engine = TriggerEngine::new();
        assert!(
            engine
                .add(Trigger {
                    name: "bad".to_string(),
                    pattern: "[".to_string(),
                    enabled: true,
                    auto_send: None,
                    auto_send_newline: false,
                    notify: false,
                    max_hits: None,
                    hits: 0,
                })
                .is_err()
        );
    }
}
