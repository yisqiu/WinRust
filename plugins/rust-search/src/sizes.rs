use std::{collections::{HashMap, VecDeque}, io::{self, Write}};
use winrust_common::mft::{Rec, ROOT};

#[derive(Default)]
pub(super) struct Sizes {
    // Directory slots store subtree bytes/count. File slots use MAX in the
    // count column, leaving the two byte counts available for search results.
    nodes: Vec<[u64; 3]>,
    mapped: Option<MappedSizes>,
}

struct MappedSizes {
    snapshot: std::sync::Arc<super::snapshot_map::Snapshot>,
    offset: usize,
    count: usize,
    len: usize,
    alternative: bool,
    updates: HashMap<usize, [u64; 3]>,
}

fn decode(bytes: &[u8]) -> [u64; 3] {
    std::array::from_fn(|i| u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap()))
}

const FILE: u64 = u64::MAX;

impl Sizes {
    pub(super) fn capacity_bytes(&self) -> usize { self.nodes.capacity() * std::mem::size_of::<[u64; 3]>() }
    pub(super) fn build(recs: &HashMap<u32, Rec>, slots: usize) -> Self {
        let mut nodes = vec![[0; 3]; slots];
        let mut pending = vec![0u32; slots];
        let mut queue = VecDeque::new();
        let eligible = |id: u32| (id as usize) < slots && (id == ROOT || id >= 24);
        for (&id, rec) in recs {
            if !eligible(id) { continue; }
            if !rec.dir {
                nodes[id as usize] = [rec.logical, rec.alloc, FILE];
            }
            if id != ROOT && eligible(rec.parent) && recs.get(&rec.parent).is_some_and(|p| p.dir) {
                pending[rec.parent as usize] += 1;
            }
        }
        queue.extend(recs.keys().copied().filter(|&id| eligible(id) && pending[id as usize] == 0));

        // One MFT record gives one contribution (including when several
        // names refer to that record). Orphans and cycles aren't followed.
        while let Some(id) = queue.pop_front() {
            let parent = recs[&id].parent;
            if id == ROOT || !eligible(parent) || !recs.get(&parent).is_some_and(|p| p.dir) {
                continue;
            }
            let [logical, disk, count] = nodes[id as usize];
            let dst = &mut nodes[parent as usize];
            dst[0] += logical;
            dst[1] += disk;
            dst[2] += if count == FILE { 1 } else { count };
            pending[parent as usize] -= 1;
            if pending[parent as usize] == 0 { queue.push_back(parent); }
        }
        Self { nodes, mapped: None }
    }

    pub(super) fn mapped_slot(&self) -> Option<bool> { self.mapped.as_ref().map(|m| m.alternative) }

    pub(super) fn mapped_bytes(&self) -> usize { self.mapped.as_ref().map_or(0, |m| m.count * 24) }

    pub(super) fn overlay_capacity(&self) -> usize { self.mapped.as_ref().map_or(0, |m| m.updates.capacity()) }

    pub(super) fn from_mapping(snapshot: std::sync::Arc<super::snapshot_map::Snapshot>, offset: usize, count: usize, alternative: bool) -> Option<Self> {
        snapshot.bytes().get(offset..offset.checked_add(count.checked_mul(24)?)?)?;
        Some(Self { nodes: Vec::new(), mapped: Some(MappedSizes {
            snapshot, offset, count, len: count, alternative, updates: HashMap::new(),
        }) })
    }

    pub(super) fn len(&self) -> usize { self.mapped.as_ref().map_or(self.nodes.len(), |m| m.len) }

    fn at(&self, id: usize) -> Option<[u64; 3]> {
        let Some(m) = &self.mapped else { return self.nodes.get(id).copied(); };
        if id >= m.len { return None; }
        if let Some(value) = m.updates.get(&id) { return Some(*value); }
        if id >= m.count { return Some([0; 3]); }
        let offset = m.offset + id * 24;
        Some(decode(&m.snapshot.bytes()[offset..offset + 24]))
    }

    pub(super) fn is_directory(&self, id: u32) -> bool {
        self.at(id as usize).is_some_and(|node| node[2] != FILE)
    }

    pub(super) fn usage(&self, id: u32) -> [u64; 3] {
        let mut u = self.at(id as usize).unwrap_or_default();
        if u[2] == FILE { u[2] = 1; }
        u
    }

    pub(super) fn adjust(&mut self, id: u32, usage: [u64; 3], added: bool) -> bool {
        let Some(mut dst) = self.at(id as usize) else { return false; };
        if dst[2] == FILE { return false; }
        for (d, n) in dst.iter_mut().zip(usage) {
            *d = if added { d.saturating_add(n) } else { d.saturating_sub(n) };
        }
        self.set(id, dst);
        true
    }

    fn set(&mut self, id: u32, node: [u64; 3]) {
        let id = id as usize;
        if let Some(m) = &mut self.mapped {
            m.len = m.len.max(id + 1);
            m.updates.insert(id, node);
        } else {
            if id >= self.nodes.len() { self.nodes.resize(id + 1, [0; 3]); }
            self.nodes[id] = node;
        }
    }

    pub(super) fn set_file(&mut self, id: u32, logical: u64, disk: u64) {
        self.set(id, [logical, disk, FILE]);
    }

    pub(super) fn set_directory(&mut self, id: u32) { self.set(id, [0; 3]); }

    pub(super) fn clear(&mut self, id: u32) {
        if (id as usize) < self.len() { self.set(id, [0; 3]); }
    }

    pub(super) fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let len = self.len();
        w.write_all(&(len as u64).to_le_bytes())?;
        let mut buf = [0; 24 * 256];
        for start in (0..len).step_by(256) {
            let count = (len - start).min(256);
            for (i, slot) in buf.chunks_exact_mut(24).take(count).enumerate() {
                for (value, cell) in self.at(start + i).unwrap().iter().zip(slot.chunks_exact_mut(8)) {
                    cell.copy_from_slice(&value.to_le_bytes());
                }
            }
            w.write_all(&buf[..count * 24])?;
        }
        Ok(())
    }

    pub(super) fn read(b: &[u8], slots: usize) -> Option<Self> {
        let count = usize::try_from(u64::from_le_bytes(b.get(..8)?.try_into().ok()?)).ok()?;
        let b = &b[8..];
        if count > slots || b.len() != count.checked_mul(24)? {
            return None;
        }
        let nodes = b.chunks_exact(24).map(|c| {
            std::array::from_fn(|i| u64::from_le_bytes(c[8 * i..8 * i + 8].try_into().unwrap()))
        }).collect();
        Some(Self { nodes, mapped: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_totals_and_snapshot() {
        let rec = |parent, dir, logical, alloc| Rec { parent, dir, logical, alloc, name: String::new(), extra_parents: None };
        let recs = HashMap::from([
            (ROOT, rec(ROOT, true, 0, 0)),
            (8, rec(ROOT, false, 100_000, 0)),
            (30, rec(ROOT, true, 0, 0)),
            (31, rec(30, true, 0, 0)),
            (32, rec(30, false, 20, 0)),
            (33, rec(31, false, 8192, 4096)),
            (34, rec(31, false, 0, 0)),
        ]);
        let sizes = Sizes::build(&recs, 35);
        assert_eq!(sizes.nodes[ROOT as usize], [8212, 4096, 3]);
        assert_eq!(sizes.nodes[30], [8212, 4096, 3]);
        assert_eq!(sizes.nodes[31], [8192, 4096, 2]);
        assert_eq!(sizes.nodes[33], [8192, 4096, FILE]);
        let mut data = Vec::new();
        sizes.write(&mut data).unwrap();
        assert_eq!(Sizes::read(&data, 35).unwrap().nodes, sizes.nodes);
        assert!(Sizes::read(&data[..data.len() - 1], 35).is_none());
    }
}
