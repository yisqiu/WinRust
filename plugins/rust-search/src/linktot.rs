use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Links(pub(super) HashMap<u32, Vec<u32>>, HashMap<u32, HashSet<u32>>);

impl Links {
    pub(super) fn capacities(&self) -> (usize, usize, usize, usize) {
        (self.0.capacity(), self.0.values().map(Vec::capacity).sum(), self.1.capacity(), self.1.values().map(HashSet::capacity).sum())
    }
    pub(super) fn write(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(&(self.0.len() as u32).to_le_bytes())?;
        for (&id, parents) in &self.0 {
            w.write_all(&id.to_le_bytes())?;
            w.write_all(&(parents.len() as u32).to_le_bytes())?;
            for p in parents { w.write_all(&p.to_le_bytes())?; }
        }
        Ok(())
    }

    pub(super) fn read(mut b: &[u8], slots: usize) -> Option<Self> {
        fn read32(b: &mut &[u8]) -> Option<u32> {
            let (value, rest) = b.split_at_checked(4)?;
            *b = rest;
            Some(u32::from_le_bytes(value.try_into().ok()?))
        }
        let count = read32(&mut b)? as usize;
        if count > slots || count > b.len()/12 { return None; }
        let mut links = HashMap::with_capacity(count);
        for _ in 0..count {
            let id = read32(&mut b)?;
            let len = read32(&mut b)? as usize;
            if id as usize >= slots || len == 0 || len > b.len()/4 { return None; }
            let mut parents = Vec::with_capacity(len);
            for _ in 0..len {
                let id = read32(&mut b)?;
                if id as usize >= slots { return None; }
                parents.push(id);
            }
            if links.insert(id,parents).is_some() { return None; }
        }
        b.is_empty().then_some(Self(links, HashMap::new()))
    }

    pub(super) fn set_locations(&mut self, locations: HashMap<u32, HashSet<u32>>) {
        self.1 = locations;
    }

    fn note(&mut self, dir:u32, id:u32, add:bool) {
        if add { self.1.entry(dir).or_default().insert(id); }
        else if let Some(ids) = self.1.get_mut(&dir) {
            ids.remove(&id);
            if ids.is_empty() { self.1.remove(&dir); }
        }
    }
}

impl Index {
    pub(super) fn chain(&self, child: u32, mut parent: u32) -> Vec<u32> {
        use winrust_common::mft::ROOT;
        let mut out = Vec::with_capacity(12);
        for _ in 0..256 {
            if parent == child { break; }
            let Some((next, _)) = self.get(parent) else { break; };
            if !self.sizes.is_directory(parent) { break; }
            out.push(parent);
            if parent == ROOT || next == parent { break; }
            parent = next;
        }
        out
    }

    pub(super) fn adjust_linked_file(&mut self, id:u32, parent:u32, usage:[u64;3], add:bool) {
        let Some(also) = self.links.0.get(&id) else {
            self.shift_ancestors(id,parent,usage,add);
            return;
        };
        let mut dirs: HashSet<_> = self.chain(id,parent).into_iter().collect();
        for &p in also { dirs.extend(self.chain(id,p)); }
        for d in dirs {
            self.sizes.adjust(d,usage,add);
            self.links.note(d,id,add);
        }
    }

    pub(super) fn add_alias_totals(&mut self) {
        for (&id, also) in &self.links.0 {
            let Some((p, _)) = self.get(id) else { continue; };
            let mut dirs: HashSet<_> = self.chain(id,p).into_iter().collect();
            let usage = self.sizes.usage(id);
            for &parent in also {
                for d in self.chain(id,parent) {
                    if dirs.insert(d) { self.sizes.adjust(d,usage,true); }
                }
            }
        }
    }

    pub(super) fn rebuild_link_locations(&mut self) {
        self.links.set_locations(self.link_location_map());
    }

    pub(super) fn link_location_map(&self) -> HashMap<u32, HashSet<u32>> {
        let mut locations = HashMap::<u32,HashSet<u32>>::new();
        for (&id, aliases) in &self.links.0 {
            let Some((p,_)) = self.get(id) else { continue; };
            for parent in std::iter::once(p).chain(aliases.iter().copied()) {
                for d in self.chain(id,parent) { locations.entry(d).or_default().insert(id); }
            }
        }
        locations
    }

    /// Moving a directory transfers its whole total. For linked files
    /// that also have a name outside the moved tree, preserve the outside
    /// copy in old ancestors and avoid double-counting in new ancestors.
    pub(super) fn transfer_link_corrections(&mut self, dir:u32, old:u32, new:u32) {
        if old == new { return; }
        let Some(members) = self.links.1.get(&dir).cloned() else { return; };
        let before: HashSet<_> = self.chain(dir,old).into_iter().collect();
        let after: HashSet<_> = self.chain(dir,new).into_iter().collect();
        if before == after { return; }
        for id in members {
            let Some(aliases) = self.links.0.get(&id) else { continue; };
            let Some((p, _)) = self.get(id) else { continue; };
            let mut inside = false;
            let mut outside = HashSet::new();
            for parent in std::iter::once(p).chain(aliases.iter().copied()) {
                let chain = self.chain(id,parent);
                if chain.contains(&dir) { inside = true; } else { outside.extend(chain); }
            }
            if !inside { continue; }
            let usage = self.sizes.usage(id);
            for &d in before.difference(&after) {
                if outside.contains(&d) { self.sizes.adjust(d,usage,true); }
                else { self.links.note(d,id,false); }
            }
            for &d in after.difference(&before) {
                if outside.contains(&d) { self.sizes.adjust(d,usage,false); }
                self.links.note(d,id,true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_subtree_move_with_a_surviving_link_counts_once() {
        let mut idx = Index::new();
        idx.insert(5,5,".");
        idx.sizes.set_directory(5);
        for (id,p,name) in [(24,5,"a"),(25,5,"b"),(26,24,"deep")] {
            idx.entry_change(id,p,name,USN_REASON_FILE_CREATE,true,None);
        }
        idx.apply_change(27,26,"file",USN_REASON_FILE_CREATE,false,
            Some((65536,65536)),Some(vec![(26,"file".into()),(25,"link".into())]));
        for id in [5,24,25,26] { assert_eq!(idx.sizes.usage(id),[65536,65536,1]); }
        let mut snapshot = Vec::new();
        idx.write_to(&mut snapshot,1,2).unwrap();
        let (mut idx,_,_) = Index::read_from(&snapshot).unwrap();
        idx.rebuild_link_locations();
        idx.entry_change(26,25,"deep",USN_REASON_RENAME_NEW_NAME,true,None);
        assert_eq!(idx.sizes.usage(24),[0,0,0]);
        for id in [5,25,26] { assert_eq!(idx.sizes.usage(id),[65536,65536,1]); }
    }
}
