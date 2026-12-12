//! Port of raze-charts `src/core/CommandStack.ts`.
//!
//! The undo history every store records into (shapes, studies, trading
//! lines), so UI, keyboard and API entry points share one history.
//!
//! A TypeScript `Command` is `{ undo(), redo() }` closing over its store. In
//! Rust a step cannot hold the store it mutates, so the stack is generic over
//! the `target` the steps mutate (the chart that owns the stores) and hands
//! it to [`Command::undo`] / [`Command::redo`]. A stack that its target owns
//! (the chart's `commands` field) undoes through [`CommandStack::undo_within`],
//! which reaches the stack through an accessor so the step can borrow the
//! whole target; the `executing` guard then works as in the TypeScript: a
//! store mutation made by undo/redo pushes nothing.

/// One undoable step. `T` is what the step mutates.
pub trait Command<T: ?Sized> {
    /// Revert the step. An error keeps the step on the undo list (the
    /// TypeScript's throw).
    fn undo(&mut self, target: &mut T) -> Result<(), String>;
    /// Re-apply the step.
    fn redo(&mut self, target: &mut T) -> Result<(), String>;
}

/// One side of a [`FnCommand`].
pub type CommandFn<T> = Box<dyn FnMut(&mut T) -> Result<(), String>>;

/// A step written as two closures: the TypeScript's `{ undo: () => …, redo: () => … }`.
pub struct FnCommand<T: ?Sized> {
    pub undo: CommandFn<T>,
    pub redo: CommandFn<T>,
}

impl<T: ?Sized> FnCommand<T> {
    pub fn new(
        undo: impl FnMut(&mut T) -> Result<(), String> + 'static,
        redo: impl FnMut(&mut T) -> Result<(), String> + 'static,
    ) -> FnCommand<T> {
        FnCommand { undo: Box::new(undo), redo: Box::new(redo) }
    }
}

impl<T: ?Sized> Command<T> for FnCommand<T> {
    fn undo(&mut self, target: &mut T) -> Result<(), String> {
        (self.undo)(target)
    }

    fn redo(&mut self, target: &mut T) -> Result<(), String> {
        (self.redo)(target)
    }
}

/// Undo steps kept by default; older steps are dropped first.
pub const DEFAULT_UNDO_LIMIT: f64 = 100.;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CommandStackOptions {
    /// Maximum number of undo steps kept (default 100). A push beyond it
    /// drops the oldest step, so long sessions do not retain every snapshot
    /// forever. `f64::INFINITY` disables the cap.
    pub limit: Option<f64>,
}

/// What [`CommandStack::suspend`] returns: hand it back to
/// [`CommandStack::resume`] to end that suppression. The TypeScript returns a
/// release closure that is idempotent; a token consumed by value can only be
/// released once.
#[must_use = "resume the stack with this token, or history stays suspended"]
#[derive(Debug)]
pub struct Suspension(());

pub struct CommandStack<T: ?Sized> {
    undo_list: Vec<Box<dyn Command<T>>>,
    redo_list: Vec<Box<dyn Command<T>>>,
    executing: bool,
    enabled_value: bool,
    suppression_depth: usize,
    limit_value: f64,
}

impl<T: ?Sized> std::fmt::Debug for CommandStack<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandStack")
            .field("undo_depth", &self.undo_list.len())
            .field("redo_depth", &self.redo_list.len())
            .field("enabled", &self.enabled())
            .field("limit", &self.limit_value)
            .finish()
    }
}

impl<T: ?Sized> Default for CommandStack<T> {
    fn default() -> CommandStack<T> {
        CommandStack::new()
    }
}

/// Which list a step is taken from and returned to.
#[derive(Clone, Copy)]
enum Direction {
    Undo,
    Redo,
}

impl<T: ?Sized> CommandStack<T> {
    /// A stack with the default limit (100 steps).
    pub fn new() -> CommandStack<T> {
        CommandStack {
            undo_list: Vec::new(),
            redo_list: Vec::new(),
            executing: false,
            enabled_value: true,
            suppression_depth: 0,
            limit_value: DEFAULT_UNDO_LIMIT,
        }
    }

    /// The TypeScript constructor. An invalid `limit` is its RangeError.
    pub fn with_options(options: CommandStackOptions) -> Result<CommandStack<T>, String> {
        let mut stack = CommandStack::new();
        if let Some(limit) = options.limit {
            stack.set_limit(limit)?;
        }
        Ok(stack)
    }

    /// Maximum undo depth.
    pub fn limit(&self) -> f64 {
        self.limit_value
    }

    /// Lowering the limit drops the oldest steps immediately. It must be a
    /// positive integer or `f64::INFINITY`.
    pub fn set_limit(&mut self, value: f64) -> Result<(), String> {
        if !(value == f64::INFINITY || (value.fract() == 0. && value >= 1.)) {
            return Err(format!(
                "[raze-charts] CommandStack limit must be a positive integer or Infinity, got {value}"
            ));
        }
        self.limit_value = value;
        self.trim();
        Ok(())
    }

    /// Steps undo() can revert.
    pub fn undo_depth(&self) -> usize {
        self.undo_list.len()
    }

    /// Steps redo() can re-apply.
    pub fn redo_depth(&self) -> usize {
        self.redo_list.len()
    }

    pub fn enabled(&self) -> bool {
        self.enabled_value && self.suppression_depth == 0
    }

    pub fn set_enabled(&mut self, value: bool) {
        self.enabled_value = value;
    }

    /// Whether an undo or redo step is running (pushes are ignored meanwhile).
    pub fn executing(&self) -> bool {
        self.executing
    }

    /// Nestable suppression for overlapping asynchronous restore operations.
    pub fn suspend(&mut self) -> Suspension {
        self.suppression_depth += 1;
        Suspension(())
    }

    /// End one [`suspend`](CommandStack::suspend).
    pub fn resume(&mut self, token: Suspension) {
        let Suspension(()) = token;
        self.suppression_depth = self.suppression_depth.saturating_sub(1);
    }

    pub fn push(&mut self, command: Box<dyn Command<T>>) {
        // Stores record their own mutations so UI, keyboard and API entry
        // points all share one history. Mutations performed by undo/redo must
        // therefore not enqueue a second, recursive command.
        if !self.enabled() || self.executing {
            return;
        }
        self.undo_list.push(command);
        self.redo_list.clear();
        self.trim();
    }

    /// Revert the newest step on `target`. Ok(false) when there is nothing to
    /// undo; an error keeps the step on the undo list and is returned.
    pub fn undo(&mut self, target: &mut T) -> Result<bool, String> {
        let Some(mut command) = self.undo_list.pop() else { return Ok(false) };
        self.executing = true;
        let result = command.undo(target);
        self.executing = false;
        self.settle(command, result, Direction::Undo)
    }

    /// Re-apply the newest undone step on `target`.
    pub fn redo(&mut self, target: &mut T) -> Result<bool, String> {
        let Some(mut command) = self.redo_list.pop() else { return Ok(false) };
        self.executing = true;
        let result = command.redo(target);
        self.executing = false;
        self.settle(command, result, Direction::Redo)
    }

    /// [`undo`](CommandStack::undo) for a stack its target owns: `stack`
    /// reaches it inside `target`. The step runs with the whole target
    /// borrowed, while the stack is marked executing so the store mutations it
    /// makes push nothing.
    pub fn undo_within(target: &mut T, stack: impl Fn(&mut T) -> &mut CommandStack<T>) -> Result<bool, String> {
        CommandStack::run_within(target, stack, Direction::Undo)
    }

    /// [`redo`](CommandStack::redo) for a stack its target owns.
    pub fn redo_within(target: &mut T, stack: impl Fn(&mut T) -> &mut CommandStack<T>) -> Result<bool, String> {
        CommandStack::run_within(target, stack, Direction::Redo)
    }

    fn run_within(
        target: &mut T,
        stack: impl Fn(&mut T) -> &mut CommandStack<T>,
        direction: Direction,
    ) -> Result<bool, String> {
        let commands = stack(target);
        let popped = match direction {
            Direction::Undo => commands.undo_list.pop(),
            Direction::Redo => commands.redo_list.pop(),
        };
        let Some(mut command) = popped else { return Ok(false) };
        commands.executing = true;
        let result = match direction {
            Direction::Undo => command.undo(target),
            Direction::Redo => command.redo(target),
        };
        let commands = stack(target);
        commands.executing = false;
        commands.settle(command, result, direction)
    }

    /// File a step that ran: onto the other list when it succeeded, back where
    /// it came from when it failed (keep history usable when a
    /// consumer-provided study or callback throws).
    fn settle(
        &mut self,
        command: Box<dyn Command<T>>,
        result: Result<(), String>,
        direction: Direction,
    ) -> Result<bool, String> {
        match (result, direction) {
            (Ok(()), Direction::Undo) => {
                self.redo_list.push(command);
                Ok(true)
            }
            (Ok(()), Direction::Redo) => {
                self.undo_list.push(command);
                Ok(true)
            }
            (Err(error), Direction::Undo) => {
                self.undo_list.push(command);
                Err(error)
            }
            (Err(error), Direction::Redo) => {
                self.redo_list.push(command);
                Err(error)
            }
        }
    }

    fn trim(&mut self) {
        let excess = self.undo_list.len() as f64 - self.limit_value;
        if excess > 0. {
            self.undo_list.drain(..excess as usize);
        }
    }

    pub fn clear(&mut self) {
        self.undo_list.clear();
        self.redo_list.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop() -> Box<dyn Command<u32>> {
        Box::new(FnCommand::new(|_: &mut u32| Ok(()), |_: &mut u32| Ok(())))
    }

    // tests/study-contract.mjs, "perf-undo-study-clones: … capped depth".
    #[test]
    fn undo_depth_is_capped() {
        let mut commands = CommandStack::<u32>::new();
        assert_eq!(commands.limit(), 100., "the undo depth defaults to 100");
        let mut undone = 0;
        for _ in 0..150 {
            commands.push(Box::new(FnCommand::new(
                |undone: &mut u32| {
                    *undone += 1;
                    Ok(())
                },
                |_: &mut u32| Ok(()),
            )));
        }
        assert_eq!(commands.undo_depth(), 100, "the oldest steps are dropped beyond the limit");
        commands.set_limit(10.).unwrap();
        assert_eq!(commands.undo_depth(), 10, "lowering the limit trims immediately");
        while commands.undo(&mut undone).unwrap() {}
        assert!(undone == 10 && commands.redo_depth() == 10, "only the retained steps undo");
        let mut custom = CommandStack::<u32>::with_options(CommandStackOptions { limit: Some(3.) }).unwrap();
        for _ in 0..5 {
            custom.push(noop());
        }
        assert_eq!(custom.undo_depth(), 3, "the limit is configurable in the constructor");
        let unlimited = CommandStack::<u32>::with_options(CommandStackOptions { limit: Some(f64::INFINITY) }).unwrap();
        assert_eq!(unlimited.limit(), f64::INFINITY, "Infinity disables the cap");
        let error = CommandStack::<u32>::with_options(CommandStackOptions { limit: Some(0.) }).unwrap_err();
        assert!(error.contains("positive integer or Infinity"));
        assert!(commands.set_limit(2.5).unwrap_err().contains("positive integer or Infinity"));
    }

    #[test]
    fn pushes_during_undo_and_while_suspended_are_ignored() {
        struct Host {
            value: i32,
            commands: CommandStack<Host>,
        }
        fn step() -> Box<dyn Command<Host>> {
            Box::new(FnCommand::new(
                |host: &mut Host| {
                    host.value -= 1;
                    // A store mutation made by undo records nothing.
                    host.commands.push(step());
                    Ok(())
                },
                |host: &mut Host| {
                    host.value += 1;
                    host.commands.push(step());
                    Ok(())
                },
            ))
        }
        let mut host = Host { value: 1, commands: CommandStack::new() };
        host.commands.push(step());
        assert!(CommandStack::undo_within(&mut host, |h| &mut h.commands).unwrap());
        assert_eq!((host.value, host.commands.undo_depth(), host.commands.redo_depth()), (0, 0, 1));
        assert!(CommandStack::redo_within(&mut host, |h| &mut h.commands).unwrap());
        assert_eq!((host.value, host.commands.undo_depth(), host.commands.redo_depth()), (1, 1, 0));
        assert!(!CommandStack::redo_within(&mut host, |h| &mut h.commands).unwrap());

        let mut commands = CommandStack::<u32>::new();
        let outer = commands.suspend();
        let inner = commands.suspend();
        commands.push(noop());
        commands.resume(inner);
        assert!(!commands.enabled(), "suppression nests");
        commands.push(noop());
        commands.resume(outer);
        assert!(commands.enabled());
        commands.push(noop());
        assert_eq!(commands.undo_depth(), 1);
        commands.set_enabled(false);
        commands.push(noop());
        assert_eq!(commands.undo_depth(), 1);
    }

    #[test]
    fn a_failing_step_stays_on_its_list() {
        let mut commands = CommandStack::<u32>::new();
        commands.push(Box::new(FnCommand::new(|_: &mut u32| Err("boom".to_string()), |_: &mut u32| Ok(()))));
        let mut target = 0;
        assert_eq!(commands.undo(&mut target), Err("boom".to_string()));
        assert_eq!((commands.undo_depth(), commands.redo_depth()), (1, 0), "history stays usable");
        commands.clear();
        assert_eq!(commands.undo(&mut target), Ok(false));
    }
}
