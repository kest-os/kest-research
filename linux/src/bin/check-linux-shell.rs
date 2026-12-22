//! Runs scripts with the shell of BusyBox, which others have built. Each must
//! print the same on Linux and on Kest, and end with the same code.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Script {
    name: &'static str,
    text: &'static str,
    /// What it prints and reports, in order.
    shows: &'static str,
    code: i32,
}

const SCRIPTS: &[Script] = &[
    Script {
        name: "words, arithmetic and choices",
        text: r#"
            name=Kest
            greet() { echo "hello $1, ${#1} letters"; }
            greet "$name"
            total=0
            for n in 1 2 3 4; do total=$((total + n * n)); done
            echo "total $total"
            while [ $total -gt 28 ]; do total=$((total - 1)); done
            case $name in K*) echo "starts with K, $total";; *) echo no;; esac
            echo "${name%t} ${name#K} ${nothing:-empty}"
        "#,
        shows: "hello Kest, 4 letters\ntotal 30\nstarts with K, 28\nKes est empty\n",
        code: 0,
    },
    Script {
        name: "programs in a pipeline",
        text: r#"
            for n in 3 1 2 3; do echo "line $n"; done |
                busybox sort | busybox uniq -c | busybox sed 's/^ *//' |
                busybox tr a-z A-Z
            busybox seq 20000 | busybox sort -rn | busybox head -n 2
            busybox seq 20000 | busybox awk '{ sum += $1 } END { print sum }'
            busybox seq 20000 | busybox sha256sum | busybox cut -c 1-16
        "#,
        shows: "1 LINE 1\n1 LINE 2\n2 LINE 3\n20000\n19999\n200010000\nf6351f5ead9a700e\n",
        code: 0,
    },
    Script {
        name: "a pipeline ends early",
        text: r#"
            busybox yes | busybox head -n 1
            echo "after $?"
        "#,
        shows: "y\nafter 0\n",
        code: 0,
    },
    Script {
        name: "exit codes",
        text: r#"
            busybox true && echo yes
            busybox false || echo "no $?"
            (exit 3); echo "subshell $?"
            busybox sh -c 'exit 4'; echo "shell $?"
            busybox sh -c 'kill -KILL $$'; echo "killed $?"
            busybox false | busybox true; echo "pipeline $?"
            nosuch 2>&1; echo "missing $?"
            ! busybox true; echo "not $?"
            exit 7
        "#,
        shows: "yes\nno 1\nsubshell 3\nshell 4\nKilled\nkilled 137\npipeline 0\n\
                sh: line 8: nosuch: not found\nmissing 127\nnot 1\n",
        code: 7,
    },
    Script {
        name: "files and redirection",
        text: r#"
            echo one > shell-a.txt; echo two >> shell-a.txt
            busybox cat < shell-a.txt
            busybox cp shell-a.txt shell-b.txt
            busybox cmp shell-a.txt shell-b.txt && echo same
            busybox mv shell-b.txt shell-c.txt
            echo shell-?.txt
            busybox wc -c shell-c.txt
            [ -f shell-b.txt ] || echo "moved"
            { echo out; echo err >&2; } > shell-a.txt 2>&1
            busybox grep -n err shell-a.txt
            busybox rm shell-a.txt shell-c.txt
            busybox cat shell-a.txt 2>&1; echo "gone $?"
            echo lost 2>&1 < shell-a.txt; echo "refused $?"
        "#,
        shows: "one\ntwo\nsame\nshell-a.txt shell-c.txt\n8 shell-c.txt\nmoved\n2:err\n\
                cat: can't open 'shell-a.txt': No such file or directory\ngone 1\n\
                sh: line 14: can't open shell-a.txt: no such file\nrefused 1\n",
        code: 0,
    },
    Script {
        name: "text for a program and from one",
        text: r#"
            x=$(busybox printf 'a b\nc\n')
            echo "$x"; echo $x
            busybox cat <<END
            here ${x%% *} $((6 * 7)) $(echo nested $(echo deep))
END
            busybox printf '1 one\n2 two\n' | while read number word; do
                echo "$word is $number"
            done
            echo 'echo "from input $0"' | busybox sh
        "#,
        shows: "a b\nc\na b c\n            here a 42 nested deep\n\
                one is 1\ntwo is 2\nfrom input sh\n",
        code: 0,
    },
    Script {
        name: "programs in the background",
        text: r#"
            busybox sh -c 'busybox sleep 0.05; exit 5' & first=$!
            (exit 6) & second=$!
            wait $first; echo "first $?"
            wait $second; echo "second $?"
            # Whether the shell also says so depends on who is faster.
            busybox sleep 60 & kill $!; wait $! 2> /dev/null; echo "stopped $?"
            for n in 1 2 3 4 5 6; do busybox sleep 0.0$n & done; wait
            echo "all $?"
        "#,
        shows: "first 5\nsecond 6\nstopped 143\nall 0\n",
        code: 0,
    },
    Script {
        name: "signals reach a script",
        text: r#"
            trap 'echo caught' USR1
            trap 'echo leaving' EXIT
            kill -USR1 $$
            echo between
            (busybox sleep 0.05; kill -USR1 $$) &
            wait $!; wait; echo done
            busybox sh -c 'trap "" TERM; kill $$; echo ignored'
        "#,
        shows: "caught\nbetween\ncaught\ndone\nignored\nleaving\n",
        code: 0,
    },
];

/// Where programs are installed: in `/bin`, or beside this one if it was
/// started by its path.
fn programs() -> PathBuf {
    let own = PathBuf::from(std::env::args_os().next().unwrap());
    match own.parent() {
        Some(place) if place != Path::new("") => place.into(),
        _ => "/bin".into(),
    }
}

fn check(script: &Script) -> Result<(), String> {
    let programs = programs();
    let output = Command::new(programs.join("busybox"))
        .args(["sh", "-c", &format!("exec 2>&1\n{}", script.text), "sh"])
        .env_clear()
        .env("PATH", &programs)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot start: {error}"))?;
    let shows = String::from_utf8_lossy(&output.stdout);
    if shows != script.shows || output.status.code() != Some(script.code) {
        return Err(format!("{}, and it printed\n{shows}", output.status));
    }
    Ok(())
}

fn main() {
    let mut failed = 0;
    for script in SCRIPTS {
        match check(script) {
            Ok(()) => println!("check {} ok", script.name),
            Err(reason) => {
                println!("check {} failed: {reason}", script.name);
                failed += 1;
            }
        }
    }
    let passed = SCRIPTS.len() - failed;
    println!("linux shell: passed={passed} failed={failed}");
    std::process::exit((failed != 0).into());
}
