# Read-only HTML dashboard

Start the read-only server on the Linux host:

```bash
work-tracker serve
```

`work-tracker serve` binds to `127.0.0.1:8787` by default. From your PC, create an SSH tunnel and open <http://127.0.0.1:8787>:

```bash
ssh -L 8787:127.0.0.1:8787 your-linux-server
```

A different socket can be selected explicitly with `work-tracker serve --bind 127.0.0.1:9000`. Binding to a non-loopback address exposes an unauthenticated dashboard and should only be done behind appropriate network controls. `just serve` in a source checkout is such a case: it runs `cargo run -- serve --bind 0.0.0.0:8787 --allow-host 192.168.4.2` with the default database, and `just serve-dev2` binds only `192.168.4.2:8787`. Set `DEV2_HOST`, `HOST`, or `PORT` to change those values (see the [justfile](../justfile)).

The dashboard answers only requests whose `Host` names `localhost` or a loopback IP, on any port, so a tunnel to another local port still works. Other hostnames get `403`. This blocks DNS rebinding, where a web page you visit re-points its own hostname at `127.0.0.1` and reads the dashboard through your tunnel. To open it under another name, pass `--allow-host NAME` (repeatable). Every response also forbids framing (`X-Frame-Options: DENY`, `frame-ancestors 'none'`).

The dashboard is read-only by design; every mutation goes through the CLI.
