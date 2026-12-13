use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    if std::env::var_os("REPLACED").is_some() {
        println!("ran replacement");
        return;
    }
    let executable = std::env::current_exe().expect("cannot locate this binary");
    let error = Command::new(executable).env("REPLACED", "1").exec();
    panic!("exec failed with {error}");
}
