use super::*;
use std::{collections::{HashMap, HashSet}, path::{Component, Path, Prefix}};
use winrust_common::mft::ROOT;

#[derive(Default)]
pub(super) struct Children(HashMap<u32, HashSet<u32>>);

impl Children {
    pub(super) fn capacities(&self) -> (usize, usize, usize) {
        (self.0.len(), self.0.capacity(), self.0.values().map(HashSet::capacity).sum())
    }
    pub(super) fn insert(&mut self, parent: u32, id: u32) {
        if parent != id { self.0.entry(parent).or_default().insert(id); }
    }

    pub(super) fn remove(&mut self, parent: u32, id: u32) {
        if let Some(set) = self.0.get_mut(&parent) {
            set.remove(&id);
            if set.is_empty() { self.0.remove(&parent); }
        }
    }

    fn under(&self, parent: u32) -> impl Iterator<Item = u32> + '_ {
        self.0.get(&parent).into_iter().flatten().copied()
    }
}

impl Index {
    pub(super) fn rebuild_children(&mut self) {
        let mut dirs = Children::default();
        for (i, e) in self.ents.iter().enumerate().skip(24) {
            if e.len != 0 && self.sizes.is_directory(i as u32) { dirs.insert(e.parent, i as u32); }
        }
        self.children = dirs;
    }

    pub(super) fn dir_sizes(&self, drive: char, path: &str) -> String {
        let mut comps = Path::new(path).components();
        let Some(Component::Prefix(prefix)) = comps.next() else { return String::new(); };
        let letter = match prefix.kind() { Prefix::Disk(c) | Prefix::VerbatimDisk(c) => c, _ => return String::new() };
        if !letter.eq_ignore_ascii_case(&(drive as u8)) || comps.next() != Some(Component::RootDir) {
            return String::new();
        }
        let mut dir = ROOT;
        for c in comps {
            let Component::Normal(c) = c else { return String::new(); };
            let Some(c) = c.to_str() else { return String::new(); };
            let mut fallback = None;
            let mut exact = None;
            for child in self.children.under(dir) {
                if let Some((_, name)) = self.get(child) {
                    if name == c { exact = Some(child); break; }
                    if name.eq_ignore_ascii_case(c) || name.to_lowercase() == c.to_lowercase() {
                        fallback = Some(child);
                    }
                }
            }
            let Some(child) = exact.or(fallback) else { return String::new(); };
            dir = child;
        }

        use std::fmt::Write;
        let mut out = String::from("DIRSIZES1\n");
        for child in self.children.under(dir) {
            if let Some((_, name)) = self.get(child).filter(|(_, name)| !name.contains(['\t', '\r', '\n'])) {
                let [logical, allocated, count] = self.sizes.usage(child);
                let _ = writeln!(out, "{name}\t{logical}\t{allocated}\t{count}");
            }
        }
        out.push_str("END\n");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_children_of_requested_directory_are_returned() {
        let mut idx = Index::new();
        idx.insert(ROOT as u64, ROOT as u64, ".");
        idx.sizes.set_directory(ROOT);
        idx.entry_change(24,5,"A",USN_REASON_FILE_CREATE,true,None);
        idx.entry_change(25,24,"B",USN_REASON_FILE_CREATE,true,None);
        idx.entry_change(26,25,"f",USN_REASON_FILE_CREATE,false,Some((123,4096)));
        assert_eq!(idx.dir_sizes('C',r"c:\a"),"DIRSIZES1\nB\t123\t4096\t1\nEND\n");
        assert!(idx.dir_sizes('D',r"C:\a").is_empty());
        idx.entry_change(25,5,"B",USN_REASON_RENAME_NEW_NAME,true,None);
        assert_eq!(idx.dir_sizes('C',r"C:\A"),"DIRSIZES1\nEND\n");
    }
}
