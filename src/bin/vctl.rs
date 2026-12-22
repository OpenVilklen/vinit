use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: vctl status | start|stop|restart NAME | poweroff | reboot");
        std::process::exit(2);
    }
    let sock = std::env::var("VINIT_SOCK").unwrap_or("/run/vinit.sock".into());
    let run = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(sock)?;
        writeln!(s, "{}", args.join(" "))?;
        let mut out = String::new();
        s.read_to_string(&mut out)?;
        Ok(out)
    };
    match run() {
        Ok(out) => {
            print!("{out}");
            if out.starts_with("error") { std::process::exit(1); }
        }
        Err(e) => { eprintln!("vctl: {e}"); std::process::exit(1); }
    }
}
