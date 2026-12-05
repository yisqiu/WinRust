//! A custom SCM install needs matching search clients after subsequent upstream updates.
pub(crate) fn owns_index_service(image: &str, exe: &str, drive: char) -> bool {
    let expected = format!("\"{exe}\" -d {drive} --service --allow ");
    image.get(..expected.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(&expected))
        && image.get(expected.len()..).is_some_and(winrust_common::reg::valid_sid)
}

pub(crate) fn held(custom: bool, name: &str) -> bool {
    custom && matches!(name, "WinRust.exe" | "rs.exe" | "rs-launcher.exe" |
        "rust-explorer.exe" | "rs-shell.exe" | "topbar.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_owned_custom_services_enable_the_hold() {
        let exe=r"C:\Program Files\rs-search\rs.exe";
        let cmd=|d, verb|format!("\"{exe}\" -d {d} {verb} --allow S-1-5-21-1-2-3-1000");
        assert!(owns_index_service(&cmd('D',"--service"),exe,'D'));
        assert!(!owns_index_service(&cmd('D',"--serve"),exe,'D'));
        assert!(!owns_index_service(&cmd('C',"--service"),exe,'D'));
        assert!(!owns_index_service(&cmd('D',"--service"),r"C:\elsewhere\rs.exe",'D'));
    }

    #[test]
    fn owners_keep_the_updater_and_related_binaries_without_holding_other_plugins() {
        for name in ["WinRust.exe","rs.exe","rs-launcher.exe","rust-explorer.exe","rs-shell.exe","topbar.exe"] {
            assert!(held(true,name));
            assert!(!held(false,name));
        }
        assert!(!held(true,"photoview.exe"));
        assert!(!held(true,"reshell.exe"));
    }
}
