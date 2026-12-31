//! Everything that works without a window. Nothing here knows about the interface.

pub mod containers;
pub mod gcloud;
pub mod hosts;
pub mod import;
mod runtime;
pub mod secrets;
pub mod sftp;
pub mod ssh;
pub mod storage;
pub mod sync;
pub mod tailscale;
pub mod tunnel;

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Files below a folder of `src`, without tests, that contain one of the words.
    fn using(folder: &Path, words: &[&str]) -> Vec<String> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(using(&path, words));
            } else if path.file_name().is_some_and(|name| name != "tests.rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap_or_default();
                let used = words.iter().filter(|word| code.contains(*word));
                found.extend(used.map(|word| format!("{} uses {word}", path.display())));
            }
        }
        found
    }

    #[test]
    fn layers_know_only_what_lies_below() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let above_ui = ["crate::pages", "crate::terminal", "crate::workspace", "crate::login"];
        let above_core = [&above_ui[..], &["crate::ui", "crate::settings", "gpui::"]].concat();
        assert_eq!(using(&src.join("core"), &above_core), Vec::<String>::new());
        assert_eq!(using(&src.join("ui"), &above_ui), Vec::<String>::new());
    }
}
