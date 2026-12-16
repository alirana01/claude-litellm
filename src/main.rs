fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    match claude_litellm::run(args) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("claude-litellm: error: {err}");
            std::process::exit(2);
        }
    }
}
