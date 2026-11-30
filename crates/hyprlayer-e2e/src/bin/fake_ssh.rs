//! An `ssh` that reaches nothing: `-G` resolves no config and every connection is refused, as
//! an unreachable host's would be.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-G") {
        std::process::exit(255);
    }
    let mut rest = args.iter();
    let mut destination = "host";
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-o" | "-F" | "-p" | "-i" | "-l" => {
                rest.next();
            }
            a if a.starts_with('-') => {}
            a => {
                destination = a;
                break;
            }
        }
    }
    eprintln!("ssh: connect to host {destination} port 22: Connection refused");
    std::process::exit(255);
}
