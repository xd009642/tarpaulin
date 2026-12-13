use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    let mut command = Command::new(std::env::current_exe().expect("cannot locate this binary"));
    match std::env::var("STAGE").as_deref() {
        Ok("last") => println!("last image"),
        Ok("first") => {
            println!("first image");
            let error = command.env("STAGE", "last").exec();
            panic!("exec failed with {error}");
        }
        _ => {
            let status = command
                .env("STAGE", "first")
                .status()
                .expect("failed to spawn child");
            assert!(status.success());
        }
    }
}
