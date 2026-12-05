use super::*;

#[derive(Default)]
pub(super) struct Matches { stamp:(u64,u64), terms:Vec<String>, ids:Vec<u32> }

impl Matches {
    fn filter(&mut self, idx:&Index, terms:&[String]) -> &[u32] {
        let stamp=(idx.epoch,idx.names_revision);
        if !self.terms.is_empty() && self.stamp==stamp && self.terms.iter().all(|old|terms.iter().any(|new|new.contains(old))) {
            if self.terms!=terms {
                self.ids.retain(|&id|idx.get(id).is_some_and(|(_,name)|terms.iter().all(|t|contains_ci(name,t))));
            }
        } else {
            self.ids=idx.par_filter_map(|id,name|terms.iter().all(|t|contains_ci(name,t)).then_some(id));
        }
        self.terms=terms.to_vec();
        self.stamp=stamp;
        &self.ids
    }
}

fn rank_candidates(idx:&Index, ids:&[u32], terms:&[String]) -> Vec<RankHit> {
    let collect=|part:&[u32]| part.iter().filter_map(|&id|rank_hit(id,idx.get(id)?.1,terms)).collect::<Vec<_>>();
    let threads=std::thread::available_parallelism().map_or(1,|n|n.get()).min(8);
    // Small searches stay on the pipe thread; broad searches only merge the best candidates.
    if ids.len() < 128_000 || threads == 1 { return collect(ids); }
    std::thread::scope(|s| {
        let collect=&collect;
        let jobs:Vec<_>=ids.chunks(ids.len().div_ceil(threads)).map(|part| s.spawn(move || {
            let mut hits=collect(part);
            trim_rank_candidates(&mut hits);
            hits
        })).collect();
        jobs.into_iter().flat_map(|j|j.join().unwrap()).collect()
    })
}

pub(super) fn render(idx:&Index, drive:char, query:&str, cache:&mut Matches) -> String {
    let Some((sort,q))=query.split_once('\t') else { return String::new(); };
    let terms=split_terms(q);
    let mut out=format!("SEARCH1\t{}\n",idx.len());
    if terms.is_empty() { out.push_str("END\n"); return out; }
    let ids=cache.filter(idx,&terms);
    let (items,total)=match sort {
        "rank" => {
            let (items,_)=rank_paths(idx,drive,rank_candidates(idx,ids,&terms));
            // The cached match list is current under the same index read lock.
            (items,ids.len())
        }
        "asc" | "desc" => {
            let mut candidates:Vec<_>=ids.iter().map(|&id|(idx.sizes.usage(id)[0],id)).collect();
            let total=candidates.len();
            let cmp=|a:&(u64,u32),b:&(u64,u32)| {
                (if sort=="asc" { a.0.cmp(&b.0) } else { b.0.cmp(&a.0) }).then(a.1.cmp(&b.1))
            };
            if candidates.len()>SHOW {
                candidates.select_nth_unstable_by(SHOW-1,cmp);
                candidates.truncate(SHOW);
            }
            candidates.sort_unstable_by(cmp);
            (candidates.into_iter().map(|(_,id)| (id,full_path(idx,drive,id))).collect(),total)
        }
        _ => return String::new(),
    };
    use std::fmt::Write;
    for (id,path) in items {
        if !path.contains(['\t','\n','\r']) {
            let _=writeln!(out,"{}\t{}\t{path}",u8::from(idx.sizes.is_directory(id)),idx.sizes.usage(id)[0]);
        }
    }
    let _=writeln!(out,"TOTAL\t{total}\nEND");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn broad_rank_preserves_exact_order_and_total() {
        let mut idx=Index::new();
        idx.insert(5,5,".");
        for id in 24..135_000 {
            let name=match id%4 {
                0=>format!("a{}.lnk",id%47), 1=>format!("za{}.exe",id%51),
                2=>format!("中a{}.txt",id%37), _=>format!("abc{}",id%43),
            };
            idx.insert(id,5,&name);
        }
        let terms=split_terms("a");
        let (expected,total)=query_ranked(&idx,'C',&terms);
        let mut cache=Matches::default();
        let reply=render(&idx,'C',"rank\ta",&mut cache);
        assert_eq!(reply.lines().skip(1).take(SHOW).map(|line|line.splitn(3,'\t').nth(2).unwrap()).collect::<Vec<_>>(),
            expected.iter().map(|(_,path)|path.as_str()).collect::<Vec<_>>());
        assert!(reply.contains(&format!("TOTAL\t{total}\n")));
    }
    #[test]
    fn orders_by_full_index_size_and_reports_count() {
        let mut idx=Index::new();
        idx.insert(5,5,".");
        idx.sizes.set_directory(5);
        for (id,size) in [(24,100),(25,500),(26,20)] {
            idx.entry_change(id,5,&format!("test{id}"),USN_REASON_FILE_CREATE,false,Some((size,4096)));
        }
        let mut cache=Matches::default();
        let desc=render(&idx,'C',"desc\ttest",&mut cache);
        assert_eq!(desc.lines().next(),Some("SEARCH1\t4"));
        assert_eq!(desc.lines().nth(1),Some("0\t500\tC:\\test25"));
        assert_eq!(desc.lines().nth(3),Some("0\t20\tC:\\test26"));
        let asc=render(&idx,'C',"asc\ttest",&mut cache);
        assert_eq!(asc.lines().nth(1),Some("0\t20\tC:\\test26"));
        idx.entry_change(27,5,"test27",USN_REASON_FILE_CREATE,false,Some((5,4096)));
        let asc=render(&idx,'C',"asc\ttest",&mut cache);
        assert_eq!(asc.lines().nth(1),Some("0\t5\tC:\\test27"));
    }
}
