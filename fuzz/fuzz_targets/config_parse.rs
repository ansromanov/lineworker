#![no_main]
//! The configuration file is read from disk and may be edited by anyone: parsing must return a
//! value or an error, never panic.
use libfuzzer_sys::fuzz_target;
use lineworker::config::File;

fuzz_target!(|text: &str| {
    if let Ok(file) = File::parse(text) {
        // What a run does with a parsed file must not panic either.
        for r in &file.repositories {
            let _ = file.for_repository(&r.name);
            let _ = file.for_repository_on(&r.name, &r.forge);
        }
    }
});
