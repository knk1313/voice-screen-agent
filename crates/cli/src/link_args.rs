// Shared by `build.rs` (through `include!`) and the tests of the `vsa`
// binary, so the rule is tested.

/// The linker arguments that put `plist` into `__TEXT,__info_plist`, one
/// word each, each after `-Xlinker`: `-Wl,` would split a path at every
/// comma.
pub fn sectcreate_args(plist: &str) -> Vec<String> {
    ["-sectcreate", "__TEXT", "__info_plist", plist]
        .iter()
        .flat_map(|word| ["-Xlinker".to_owned(), (*word).to_owned()])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comma_in_the_path_stays_inside_one_linker_word() {
        let args = sectcreate_args("/Users/a,b/vsa/Info.plist");
        assert_eq!(
            args,
            vec![
                "-Xlinker",
                "-sectcreate",
                "-Xlinker",
                "__TEXT",
                "-Xlinker",
                "__info_plist",
                "-Xlinker",
                "/Users/a,b/vsa/Info.plist",
            ]
        );
        assert!(!args.iter().any(|a| a.starts_with("-Wl,")));
    }
}
