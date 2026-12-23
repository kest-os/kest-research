//! Each service reports which peers it can reach. The main program knows
//! the expected answers independently of the order in the services file.
#![no_std]
#![no_main]

use kest::object::{Channel, Message};
use kest::startup::{self, LISTEN};
use kest::testing::{Outcome, Report, ensure};
use kest::{FOREVER, system};

kest::main!(main);

const NAMES: [&str; 4] = ["base", "side", "middle", "top"];
const PROMISE: &str = "services can call exactly their declared peers across restarts";
const IDENTIFY: u64 = 1;

fn main() -> u64 {
    if let Some(listen) = startup::grant(LISTEN) {
        return serve(Channel::from_raw(listen));
    }
    let mut report = Report::new("init", 0);
    if report.holds(PROMISE, check()).is_err() {
        return 1;
    }
    report.finish();
    0
}

fn serve(listen: Channel) -> u64 {
    let name = core::str::from_utf8(startup::arguments()).unwrap();
    let id = system::pack(name).unwrap();
    let mut checked = false;
    while let Ok(Message::Call { words, token, .. }) = listen.receive(FOREVER) {
        let reply = if words[0] == IDENTIFY {
            [id, u64::from(checked), 0, 0]
        } else {
            checked = true;
            NAMES.map(|peer| {
                if startup::grant(peer).is_none() {
                    return 0;
                }
                // Only call expected peers. An unexpected grant could
                // point back to us and block the test.
                let expected = words.contains(&system::pack(peer).unwrap());
                if !expected {
                    return u64::MAX;
                }
                let answer = startup::channel(peer).call([IDENTIFY, 0, 0, 0]);
                answer.map_or(u64::MAX, |answer| answer[0])
            })
        };
        let _ = token.reply(reply);
    }
    1
}

fn check() -> Outcome {
    let mut expected = [[0; 4]; 4];
    if startup::arguments() != b"none" {
        expected[2][0] = system::pack("base").unwrap();
        expected[3][1] = system::pack("side").unwrap();
        expected[3][2] = system::pack("middle").unwrap();
    }
    let verify = |restarted: Option<&str>| {
        for (name, wanted) in NAMES.into_iter().zip(expected) {
            ensure(
                startup::grant(name).is_some(),
                "the main program lost a service",
            )?;
            let service = startup::channel(name);
            // A successful restart must have replaced just this instance.
            let checked = restarted.is_some_and(|other| other != name);
            let identity = [system::pack(name).unwrap(), u64::from(checked), 0, 0];
            ensure(
                service.call([IDENTIFY, 0, 0, 0]) == Ok(identity),
                "the wrong instance answered",
            )?;
            let reply = service.call(wanted);
            ensure(reply == Ok(wanted), "a service has the wrong peers")?;
        }
        Ok(())
    };
    verify(None)?;
    for name in NAMES {
        system::restart(&startup::channel(system::NAME), name).map_err(|_| "restart failed")?;
        verify(Some(name))?;
    }
    Ok(())
}
