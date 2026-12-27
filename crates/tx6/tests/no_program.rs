//! A flash with nothing in it: the machine says so and the process goes on.

#![cfg(machine)]

use tx6::{Config, Machine, FLASH_SIZE};

#[test]
fn an_empty_flash_is_an_error() {
    let c = Config {
        flash: vec![0xff; FLASH_SIZE],
        ..Config::default()
    };
    let why = Machine::open(&c).err().unwrap();
    assert!(why.contains("bad boot block"), "{why}");
}
