# pcmon-rs

My own take on HWiNFO, for a Linux terminal. Think htop and amdgpu_top mixed into one screen, with the sensors I would otherwise go looking for by hand.

Just a random experiment to get the metrics I care about out of my own machine (Intel CPU, AMD GPU, liquid cooler, a couple of disks). It is written in Rust and it knows my hardware by name.

It does not know yours. On your PC it will show CPU, memory, processes and network, then stare blankly at everything else.

## Make it yours

Give this prompt to your Claude Code, Codex, Antigravity or whatever chatbot you keep around:

```
This repo is a terminal hardware monitor written for one specific machine:
Intel CPU (coretemp), AMD GPU (amdgpu), it87 fan chip, NZXT Kraken cooler,
disks nvme0n1 and sdb. Adapt it to my machine.

1. Look at what my hardware exposes in /sys/class/hwmon, /sys/class/drm,
   /sys/block and /proc.
2. Change the detection in src/sensors.rs and the constants in src/config.rs
   to match. Hide what my machine does not have, do not show empty fields.
3. Keep the rules: normal user, no sudo, reads only /proc and /sys, starts no
   other program, opens no network connection, no dependency besides libc.
4. Run cargo test and cargo clippy, then show me both screens with
   ./target/release/pcmon-rs --once 1 and --once 2.
```

## What it is for

I run long jobs on the GPU and every now and then one gets slower for no visible reason. The usual monitors tell you how busy and how hot things are. They do not tell you that something is being held back.

This one does. It raises an alert, with the cause, when:

- the CPU is being thermally throttled
- the GPU is sitting at its power limit
- the GPU is throttling for heat, or its clock is being held down
- a temperature is getting close to the limit the driver declares

An alert stays on screen for 10 seconds after the cause is gone, so a short one does not slip by while you look away.

The other requirement: a monitor should not be a load. This one uses about 0.2% of one core while refreshing once per second. It started life as a Bash script, which managed 0.5 to 0.7%. Respect to Bash, but here we are.

## How it is built

Two screens. The summary fits in 80x12, so it can live in a corner. The details screen has per-core load and temperature, fans, disks, network, GPU and the process tables. Tab switches between them.

It runs as a normal user and only reads. Everything comes from `/proc` and `/sys`, plus `/etc/os-release` and `/etc/localtime` once at startup. It never starts another program and never opens a socket. I checked with strace instead of trusting myself.

Process names are treated as untrusted data. Control characters and escape sequences are stripped before printing, so a process with a creative name cannot repaint your terminal.

One dependency, `libc`, linked statically. The result is a single file of about 1.6 MB.

There is no config file. The settings are constants in `src/config.rs` and yes, you recompile. See the prompt above.

## CPU watts

The kernel lets only root read the CPU energy counter, and for a good reason (look up the Platypus attack). So `rapl/` holds a tiny service that runs as root, reads the counter once per second and writes only the average watts to a file in `/run`. The monitor reads that file like any other.

It is optional. Without it you just get no CPU watts.

```
# first set Group= in rapl/pcmon-rapl.service to your own group
sudo install -m 755 rapl/pcmon-rapl /usr/local/sbin/
sudo install -m 644 rapl/pcmon-rapl.service /etc/systemd/system/
sudo systemctl enable --now pcmon-rapl
```

## Build and run

```
cargo build --release
./target/release/pcmon-rs
```

The static link needs the static C library (`libc6-dev` on Ubuntu).

Keys: Tab switches screen, 1 and 2 pick one, p pauses, q quits. `--once 1` prints one screen and exits, `--help` has the rest.

## Fine print

Tested on exactly one computer. Mine.
