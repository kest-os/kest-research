//! A project owns the entries below one top-level directory. A file keeps
//! its project even when it loses its name and its parent disappears.

use super::*;
use kest::files::Allowance;

#[derive(Clone, Copy)]
struct Project {
    name: Name,
    entries: u32,
    blocks: u32,
}

#[derive(Default)]
pub struct Limits([Option<Project>; 16]);

impl Limits {
    /// Each argument is NAME:ENTRIES:BLOCKS.
    pub fn parse(arguments: &[u8]) -> Option<Self> {
        let mut limits = Self::default();
        for (index, word) in core::str::from_utf8(arguments)
            .ok()?
            .split_ascii_whitespace()
            .enumerate()
        {
            let mut fields = word.split(':');
            let name = Name::new(fields.next()?.as_bytes())?;
            let entries = fields.next()?.parse().ok()?;
            let blocks = fields.next()?.parse().ok()?;
            if fields.next().is_some()
                || matches!(name.as_bytes(), b"." | b"..")
                || limits.index(name).is_some()
            {
                return None;
            }
            *limits.0.get_mut(index)? = Some(Project {
                name,
                entries,
                blocks,
            });
        }
        Some(limits)
    }

    pub(super) fn index(&self, name: Name) -> Option<u8> {
        self.0
            .iter()
            .map_while(Option::as_ref)
            .position(|project| project.name == name)
            .map(|index| index as u8)
    }
}

impl<D: Disk> Volume<'_, D> {
    /// The directory tree has already been checked. Parents may follow
    /// their children in the table, so follow each path to its first name.
    pub(super) fn restore_projects(&mut self) -> core::result::Result<(), Unusable> {
        if self.limits.0[0].is_none() {
            return Ok(());
        }
        for slot in 0..FILES {
            let Some(mut top) = self.tables.files[slot].as_ref() else {
                continue;
            };
            while top.record.directory != ROOT {
                top = self.at(top.record.directory).ok_or(Unusable::Damaged)?;
            }
            let project = self.limits.index(top.record.name);
            if project.is_some() && top.record.kind != Kind::Directory {
                return Err(Unusable::NotDirectory);
            }
            if let Some(entry) = &mut self.tables.files[slot] {
                entry.project = project;
            }
        }
        Ok(())
    }

    pub(super) fn project(&self, directory: Place) -> Option<u8> {
        if directory == ROOT {
            return None;
        }
        self.at(directory)?.project
    }

    pub(super) fn project_for_creation(
        &self,
        directory: Place,
        name: Name,
        kind: Kind,
    ) -> Result<Option<u8>> {
        if directory == ROOT {
            let project = self.limits.index(name);
            if project.is_some() && kind != Kind::Directory {
                return Err(Failure::Invalid);
            }
            return Ok(project);
        }
        let project = self.project(directory);
        if let Some(index) = project {
            let used = self.count(index);
            if used.entries >= used.entry_limit {
                return Err(Failure::NoSpace);
            }
        }
        Ok(project)
    }

    pub fn allowance(&self, name: Name) -> Result<Allowance> {
        let index = self.limits.index(name).ok_or(Failure::NotFound)?;
        Ok(self.count(index))
    }

    /// Count the live table so a partial write or the last close of a
    /// removed file cannot leave a separate counter out of date.
    fn count(&self, index: u8) -> Allowance {
        let project = self.limits.0[index as usize].unwrap();
        let mut used = Allowance {
            entries: 0,
            blocks: 0,
            entry_limit: project.entries,
            block_limit: project.blocks,
        };
        for entry in self.tables.files.iter().flatten() {
            if entry.project == Some(index) && entry.record.directory != ROOT {
                used.entries += 1;
                used.blocks += blocks(entry.record.size);
            }
        }
        used
    }

    pub(super) fn check_growth(&self, slot: usize, extra: u64) -> Result<()> {
        if extra != 0
            && let Some(index) = self.tables.files[slot]
                .as_ref()
                .and_then(|entry| entry.project)
        {
            let used = self.count(index);
            if used.blocks + extra > u64::from(used.block_limit) {
                return Err(Failure::NoSpace);
            }
        }
        Ok(())
    }
}
