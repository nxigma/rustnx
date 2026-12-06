# Forwarded Headers

`use_forwarded_headers()` processes `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host`, and RFC 7239 `Forwarded` headers from trusted reverse proxies to populate `ctx.client_ip()`, `ctx.scheme()`, `ctx.is_https()`, and `ctx.host()`.

## Configuration

```rust
let mut builder = WebApplication::builder();
builder.configure_forwarded_headers(|opts| {
    opts.known_networks.push("10.0.0.0/8".to_string());
    opts.forward_limit = Some(2);
    opts.allowed_hosts.push("api.example.com".to_string());
});

let mut app = builder.build();
app.use_forwarded_headers();
```

- By default, only loopback proxies (`127.0.0.1` and `::1`) are trusted with `forward_limit = Some(1)`.
- Multi-line and comma-separated `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host`, and RFC 7239 `Forwarded` headers are evaluated right-to-left so client-supplied leftmost entries cannot spoof proxy-appended values.
- `allowed_hosts` is empty by default and fails closed: `X-Forwarded-Host` / `Forwarded: host=` values are ignored unless explicitly listed in `opts.allowed_hosts`.
- Untrusted peers cannot spoof forwarded headers.
- Set `opts.trust_all = true` when running behind managed cloud load balancers or Kubernetes ingress where peer IPs are dynamic.
