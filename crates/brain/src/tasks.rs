//! The task and notes store: what the user asked for, which request is
//! active, and the notes the model keeps for later turns.
//!
//! In memory and owned by one brain: it lives across runs of that brain, so
//! a follow-up request still sees earlier tasks and notes.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Active,
    Queued,
    Done,
}

impl TaskStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Queued => "queued",
            Self::Done => "done",
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub id: u64,
    pub title: String,
    pub status: TaskStatus,
}

#[derive(Clone, Debug)]
struct Note {
    task: Option<u64>,
    text: String,
}

/// At most one task is active at a time.
#[derive(Clone, Debug, Default)]
pub struct TaskStore {
    tasks: Vec<Task>,
    notes: Vec<Note>,
    last_id: u64,
}

impl TaskStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a task. It becomes active when `activate` is set or nothing is
    /// active; otherwise it is queued.
    pub fn add(&mut self, title: &str, activate: bool) -> Task {
        self.last_id += 1;
        let status = if activate || self.active().is_none() {
            self.deactivate();
            TaskStatus::Active
        } else {
            TaskStatus::Queued
        };
        let task = Task {
            id: self.last_id,
            title: title.to_owned(),
            status,
        };
        self.tasks.push(task.clone());
        task
    }

    fn deactivate(&mut self) {
        for t in &mut self.tasks {
            if t.status == TaskStatus::Active {
                t.status = TaskStatus::Queued;
            }
        }
    }

    /// Make `id` the active task. `None` when there is no such task.
    pub fn activate(&mut self, id: u64) -> Option<Task> {
        self.get(id)?;
        self.deactivate();
        let task = self.tasks.iter_mut().find(|t| t.id == id)?;
        task.status = TaskStatus::Active;
        Some(task.clone())
    }

    /// Mark `id` done. `None` when there is no such task.
    pub fn done(&mut self, id: u64) -> Option<Task> {
        let task = self.tasks.iter_mut().find(|t| t.id == id)?;
        task.status = TaskStatus::Done;
        Some(task.clone())
    }

    pub fn get(&self, id: u64) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn active(&self) -> Option<&Task> {
        self.tasks.iter().find(|t| t.status == TaskStatus::Active)
    }

    /// Every task, oldest first.
    pub fn list(&self) -> &[Task] {
        &self.tasks
    }

    /// Keep a note for the active task (or for none).
    pub fn note(&mut self, text: &str) {
        let task = self.active().map(|t| t.id);
        self.notes.push(Note {
            task,
            text: text.to_owned(),
        });
    }

    /// The newest `limit` notes, oldest first: of `task`, or of all tasks.
    pub fn notes(&self, task: Option<u64>, limit: usize) -> Vec<String> {
        let mut out: Vec<String> = self
            .notes
            .iter()
            .rev()
            .filter(|n| task.is_none() || n.task == task)
            .take(limit)
            .map(|n| n.text.clone())
            .collect();
        out.reverse();
        out
    }

    /// `#1 [active] title` per open task, or "none".
    pub fn summary(&self) -> String {
        let lines: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| t.status != TaskStatus::Done)
            .map(|t| format!("#{} [{}] {}", t.id, t.status, t.title))
            .collect();
        if lines.is_empty() {
            "none".to_owned()
        } else {
            lines.join("\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_task_is_active_and_later_ones_queue() {
        let mut s = TaskStore::new();
        let a = s.add("write the report", false);
        let b = s.add("book a room", false);
        assert_eq!(a.status, TaskStatus::Active);
        assert_eq!(b.status, TaskStatus::Queued);
        assert_eq!(
            s.summary(),
            "#1 [active] write the report\n#2 [queued] book a room"
        );
    }

    #[test]
    fn activate_moves_the_active_mark_and_done_hides_a_task() {
        let mut s = TaskStore::new();
        s.add("a", false);
        s.add("b", false);
        assert_eq!(s.activate(2).map(|t| t.status), Some(TaskStatus::Active));
        assert_eq!(s.get(1).map(|t| t.status), Some(TaskStatus::Queued));
        assert!(s.activate(9).is_none());
        assert!(s.done(2).is_some());
        assert!(s.active().is_none());
        assert_eq!(s.summary(), "#1 [queued] a");
        assert!(s.done(9).is_none());
        s.done(1);
        assert_eq!(s.summary(), "none");
    }

    #[test]
    fn notes_belong_to_the_active_task() {
        let mut s = TaskStore::new();
        s.add("a", true);
        s.note("one");
        s.note("two");
        s.add("b", true);
        s.note("three");
        assert_eq!(s.notes(Some(1), 10), vec!["one", "two"]);
        assert_eq!(s.notes(Some(2), 10), vec!["three"]);
        assert_eq!(s.notes(None, 2), vec!["two", "three"]);
    }
}
