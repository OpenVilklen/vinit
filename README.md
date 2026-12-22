# vinit

A small init system (PID 1) written in Rust.

## Build
    cargo build --release

## Install (inside the distro, not on your own machine)
    install target/release/vinit /sbin/vinit
    install target/release/vctl  /usr/bin/vctl
    mkdir -p /etc/vinit/services && cp services/*.service /etc/vinit/services/

Then add `init=/sbin/vinit` to the kernel command line in the bootloader.

## Service file (/etc/vinit/services/NAME.service)
    # comments go on their own line
    exec = /usr/sbin/sshd -D
    type = simple
    restart = on-failure
    requires = a b
    after = a b

- `exec`: command to run; it must stay in the foreground
- `type`: `simple` or `oneshot` (runs once and exits)
- `restart`: `never`, `on-failure` or `always`
- `requires`: services that must succeed first
- `after`: ordering only

## Control
    vctl status
    vctl start|stop|restart NAME
    vctl poweroff | reboot

Logs are in /var/log/vinit/

## Reading the code
1. `main()` in src/main.rs: the main loop
2. `schedule` and `deps_ready`: start order
3. `reap`: collecting dead processes and restarting
4. `shutdown_step`: stopping in reverse order
5. src/sys.rs: kernel interaction (signals, mount, reboot)
