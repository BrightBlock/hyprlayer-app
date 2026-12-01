//! An `ssh` that reaches nothing: `-G` resolves no config and every connection is refused, as
//! an unreachable host's would be.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-G") {
        std::process::exit(255);
    }
    // The first word that is neither an option nor an option's value.
    let takes_value = |i: usize| {
        i.checked_sub(1)
            .is_some_and(|p| matches!(args[p].as_str(), "-o" | "-F" | "-p" | "-i" | "-l"))
    };
    let destination = args
        .iter()
        .enumerate()
        .find(|(i, arg)| !arg.starts_with('-') && !takes_value(*i))
        .map_or("host", |(_, arg)| arg.as_str());
    eprintln!("ssh: connect to host {destination} port 22: Connection refused");
    std::process::exit(255);
}
