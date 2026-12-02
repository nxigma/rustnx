# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-03

### Added

- **`tsnx-core`**:
  - Cargo workspace discovery (`cargo metadata`), topological dependency graph (`petgraph`), and cycle detection.
  - Project scaffolding for `console`, `library`, and `webapi` templates.
  - Manifest editing helpers (`toml_edit`) for workspace initialization, member add/remove, and inter-crate path dependencies.
- **`tsnx-cli` (`tsnx`)**:
  - Commands: `new`, `build`, `run`, `test`, `check`, `restore`, `clean`, `watch`, `graph`, `workspace` (`init`, `list`, `add`, `remove`), and `ref` (`add`, `remove`, `list`).
- **`tsnx-hosting`**:
  - Dependency Injection container with `Singleton`, `Scoped`, and `Transient` lifetimes, trait-object registration (`dyn Trait`), multi-registration (`get_all`), `Token<T>`, `ServiceInstaller`, build-time validation (`validate_on_build`), and reverse-order `AsyncDispose`.
  - Layered `Configuration` (`Memory`, `Json`, `EnvironmentVariables`, `CommandLine`) with typed section binding (`bind::<T>`).
  - `Options<T>` pattern with fluent `OptionsBuilder`, configuration binding, validation callbacks, and `StartupValidator`.
  - `HostApplicationBuilder`, `Host`, `HostedService`, `BackgroundService` (with `StopHost` / `Ignore` exception behavior), `HostApplicationLifetime`, and `SIGINT`/`SIGTERM` graceful shutdown.
- **`tsnx-web`**:
  - `WebApplicationBuilder`, `WebApplication`, and `WebServer` integrated with `HostApplicationBuilder` and `Host` lifecycle.
  - Radix routing (`matchit`), `RouteGroup` nesting, automatic `HEAD`/`OPTIONS`/`405 Allow`, and route metadata.
  - Declarative `From*` extractors (`FromRoute`, `FromQuery`, `FromHeader`, `FromBody`, `FromServices`, `FromServicesArc`), `RequestContext` / `HttpContext`, and `Results` (`json`, `text`, `created`, `stream`, `problem`).
  - Composable middleware pipeline, `CorsOptions`, `ForwardedHeadersOptions`, `RateLimiterOptions` (Fixed Window, Token Bucket, Concurrency), `EndpointFilter`, `ExceptionHandlerPipeline`, and RFC 9457 Problem Details.
