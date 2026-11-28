#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: compact_runner::fuzz_api::install_crash_hook(),
    |data: &[u8]| compact_runner::fuzz_api::config_toml(data)
);
