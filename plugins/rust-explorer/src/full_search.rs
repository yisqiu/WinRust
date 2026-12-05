use super::*;
use std::{sync::{OnceLock, atomic::AtomicU64, mpsc}, time::Instant};
use winrust_common::search::{SearchOrder, search_all};

pub(super) const READY:u32 = WM_APP + 66;
pub(super) const DATES:u32 = WM_APP + 67;
static JOBS:[OnceLock<mpsc::Sender<Job>>;2]=[OnceLock::new(),OnceLock::new()];
static LATEST:[AtomicU64;2]=[AtomicU64::new(0),AtomicU64::new(0)];

#[derive(Clone)]
struct Job { hwnd:usize, pane:usize, generation:u64, dir:PathBuf, query:String, order:SearchOrder, start:Instant }
struct Reply { job:Job, rows:Vec<Row>, total:usize, source:bool, indexed:usize }
type DateReply = (Job,Vec<(String,u64,i32)>);

fn current(j:&Job)->bool { LATEST[j.pane].load(Relaxed)==j.generation }

fn post<T>(hwnd:usize,msg:u32,data:T) {
    let p=Box::into_raw(Box::new(data));
    if unsafe { PostMessageW(hwnd as HWND,msg,p as usize,0) }==0 {
        unsafe{drop(Box::from_raw(p))}
    }
}

pub(super) fn cancel(pane:usize) { LATEST[pane].store(0,Relaxed); }

pub(super) fn input(h:HWND, edit:HWND) {
    if !ST.with_borrow(|st| st.edit==edit) { return; }
    let text=unsafe {
        let mut text=vec![0u16;GetWindowTextLengthW(edit) as usize+1];
        let n=GetWindowTextW(edit,text.as_mut_ptr(),text.len() as i32) as usize;
        String::from_utf16_lossy(&text[..n])
    };
    if let Some(q)=text.trim_start().strip_prefix('?') { start(h,q.trim()); }
}

pub(super) fn start(h:HWND, q:&str) {
    let pane=PANE.get();
    if q.is_empty() && ui::search_text().is_none_or(|q| q.is_empty()){return;}
    unsafe { workspace::begin_search(h, pane); }
    let generation=start_generation(pane,true);
    LATEST[pane].store(generation,Relaxed);
    folder_sizes::new_listing(pane);
    ui::set_search(Some(q.to_owned()));
    let order=match sort_order() { (3,true)=>SearchOrder::SizeAsc, (3,false)=>SearchOrder::SizeDesc, _=>SearchOrder::Rank };
    let job=Job { hwnd:h as usize, pane,generation,dir:cur_dir(),query:q.to_owned(),order,start:Instant::now() };
    if q.is_empty(){post(job.hwnd,READY,Reply {job,rows:vec![],total:0,source:true,indexed:0});return;}
    let tx=JOBS[pane].get_or_init(||{
        let (tx,rx)=mpsc::channel::<Job>();
        std::thread::spawn(move || {
            while let Ok(mut job)=rx.recv() {
                while let Ok(new)=rx.try_recv(){job=new;}
                if !current(&job){continue;}
                let result=search_all(&job.query,job.order);
                let (mut rows,total,source,indexed)=match result {
                    Some(page)=>{
                        let rows=page.hits.into_iter().map(|hit|{
                            let mut r=row(hit.path,None);
                            r.dir=hit.directory;
                            r.size=hit.bytes;
                            r
                        }).collect();
                        (rows,page.total,true,page.indexed)
                    }
                    None=>{
                        let (rows,_,_)=local_search(&job.dir,&job.query);
                        let n=rows.len();
                        (rows,n,false,0)
                    }
                };
                if !source { match job.order {
                    SearchOrder::Rank=>{},
                    SearchOrder::SizeAsc=>rows.sort_by_key(|r|r.size),
                    SearchOrder::SizeDesc=>rows.sort_by_key(|r|std::cmp::Reverse(r.size)),
                } }
                if current(&job) { post(job.hwnd,READY,Reply {job,rows,total,source,indexed}); }
            }
        });
        tx
    });
    let _=tx.send(job);
}

pub(super) unsafe fn handle(raw:usize) {
    let Reply{job,mut rows,total,source,indexed}=unsafe{*Box::from_raw(raw as *mut Reply)};
    if !current(&job) || start_generation(job.pane,false)!=job.generation {return;}
    let h=job.hwnd as HWND;
    in_pane(job.pane,|| {
        let n=rows.len();
        let paths:Vec<_>=rows.iter().take(100).map(|r|(r.name.clone(),r.dir)).collect();
        if source && !rows.is_empty() {
            static GENERIC:OnceLock<[i32;2]>=OnceLock::new();
            let icons=GENERIC.get_or_init(||[icon_of(&PathBuf::from("file.dat"),false),icon_of(&PathBuf::from("folder"),true)]);
            for r in &mut rows {r.icon=icons[usize::from(r.dir)];}
        }
        let scope=if source { "" } else { " (local)" };
        let title=tf!("поиск: {} — {}{}", "Search: {} — {}{}", ja: "検索：{} — {}{}", pt: "Pesquisa: {} — {}{}", zh: "搜索：{} — {}{}", job.query,total,scope);
        unsafe {SetWindowTextW(h,w(&title).as_ptr());}
        let list=workspace::replace_search_rows(job.pane, rows);
        reset_thumbs();
        put(list,LVM_DELETEALLITEMS,0,0);
        put(list,LVM_SETITEMCOUNT,n,0);
        unsafe { ui::status_dirty(h); }
        if option_env!("WINRUST_QA_PIPE_SUFFIX").is_some() && let Some(log)=env::var_os("WINRUST_QA_SEARCH_LOG") {
            unsafe { windows_sys::Win32::Graphics::Gdi::UpdateWindow(list); }
            use std::io::Write;
            if let Ok(mut f)=fs::OpenOptions::new().create(true).append(true).open(log){
                let sizes=ST.with_borrow(|st| st.rows.iter().take(10).map(|r|r.size).collect::<Vec<_>>());
                let _=writeln!(f,"EXPLORER query={:?} sort={:?} indexed={indexed} rows={n} elapsed_ms={:.3} sizes={sizes:?}",
                    job.query,job.order,job.start.elapsed().as_secs_f64()*1000.);
            }
        }
        if source && !paths.is_empty(){
            std::thread::spawn(move || {
                let mut dates=Vec::new();
                for (p,dir) in paths {
                    if !current(&job){return;}
                    let path=PathBuf::from(&p);
                    let modified=fs::metadata(&path).map_or(0,|m|m.last_write_time());
                    let icon=icon_of(&path,dir);
                    dates.push((p,modified,icon));
                }
                if current(&job){post(job.hwnd,DATES,(job,dates));}
            });
        }
    });
}

pub(super) unsafe fn dates(raw:usize) {
    let (job,dates)=unsafe{*Box::from_raw(raw as *mut DateReply)};
    if !current(&job) || start_generation(job.pane,false)!=job.generation{return;}
    let dates:std::collections::HashMap<_,_>=dates.into_iter().map(|(p,t,i)|(p,(t,i))).collect();
    in_pane(job.pane,|| {
        let list=ST.with_borrow_mut(|st|{
            for r in &mut st.rows { if let Some(&(time,icon))=dates.get(&r.name){r.time=time;r.icon=icon;} }
            st.list
        });
        unsafe {InvalidateRect(list,ptr::null(),0);}
    });
}
