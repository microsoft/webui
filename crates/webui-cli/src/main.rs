// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

mod commands;
mod utils;

use clap::{CommandFactory, Parser};
use commands::Commands;
use utils::output::OutputFormat;

#[derive(Parser)]
#[command(name = "webui", about = "WebUI build tool")]
struct Cli {
    /// Output format: `human` (colorized terminal, default) or `json`
    /// (machine-readable diagnostics on stdout for editors, CI, and tools).
    #[arg(long, value_enum, default_value_t = OutputFormat::Human, global = true)]
    format: OutputFormat,

    #[command(subcommand)]
    command: Option<Commands>,
}

fn main() {
    let cli = Cli::parse();
    utils::output::set_format(cli.format);

    let Some(command) = &cli.command else {
        Cli::command().print_help().ok();
        return;
    };

    let result = match command {
        Commands::App(args) => commands::app::execute(args),
        Commands::Build(args) => commands::build::execute(args).map(|()| 0),
        Commands::Press(args) => {
            commands::sidecar::execute(commands::sidecar::Sidecar::Press, args).map(|()| 0)
        }
        Commands::Inspect(args) => commands::inspect::execute(args).map(|()| 0),
        Commands::I18n(args) => commands::i18n::execute(args).map(|()| 0),
        Commands::Init(args) => commands::init::execute(args).map(|()| 0),
        Commands::Sdk(args) => commands::sdk::execute(args),
        Commands::Reference(args) => commands::native::reference(args).map(|()| 0),
        Commands::Serve(args) => commands::serve::execute(args),
    };

    match result {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(err) => std::process::exit(utils::error::exit_code(&err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_defaults_and_server_choices() -> Result<(), clap::Error> {
        let cli = Cli::try_parse_from(["webui", "init"])?;
        let Some(Commands::Init(init)) = cli.command else {
            panic!("expected init command");
        };
        assert_eq!(init.server, commands::init::Server::Rust);
        assert_eq!(init.path, std::path::Path::new("."));
        assert!(!init.install && !init.ai_skill);
        for server in ["rust", "dotnet", "c", "cpp", "node", "bun", "go"] {
            let cli = Cli::try_parse_from([
                "webui",
                "init",
                "my-app",
                "--server",
                server,
                "--no-interactive",
                "--package-manager",
                "pnpm",
            ])?;
            let Some(Commands::Init(init)) = cli.command else {
                panic!("expected init command");
            };
            assert_eq!(init.server.name(), server);
            assert!(init.no_interactive);
            assert_eq!(
                init.package_manager,
                Some(commands::init::PackageManager::Pnpm)
            );
        }
        assert!(Cli::try_parse_from(["webui", "init", "--server", "python"]).is_err());
        let cli = Cli::try_parse_from(["webui", "init", "--package-manager", "bun"])?;
        let Some(Commands::Init(init)) = cli.command else {
            panic!("expected init command");
        };
        assert_eq!(init.server, commands::init::Server::Rust);
        assert_eq!(
            init.package_manager,
            Some(commands::init::PackageManager::Bun)
        );
        assert!(Cli::try_parse_from(["webui", "init", "--package-manager", "cargo"]).is_err());
        assert!(Cli::try_parse_from(["webui", "init", "--force"]).is_err());
        Ok(())
    }

    #[test]
    fn shutdown_timeout_is_opt_in_and_positive() -> Result<(), clap::Error> {
        for watch in [false, true] {
            let mut args = vec!["webui", "serve"];
            if watch {
                args.push("--watch");
            }
            let cli = Cli::try_parse_from(&args)?;
            let Some(Commands::Serve(serve)) = cli.command else {
                panic!("expected serve command");
            };
            assert_eq!(serve.shutdown_timeout, None);
            for value in ["1", "30"] {
                let cli =
                    Cli::try_parse_from(args.iter().copied().chain(["--shutdown-timeout", value]))?;
                let Some(Commands::Serve(serve)) = cli.command else {
                    panic!("expected serve command");
                };
                assert_eq!(
                    serve.shutdown_timeout.map(std::num::NonZeroU64::get),
                    value.parse().ok()
                );
            }
            for value in ["0", "-1", "1.5", "invalid"] {
                assert!(Cli::try_parse_from(
                    args.iter().copied().chain(["--shutdown-timeout", value])
                )
                .is_err());
            }
        }
        assert!(Cli::try_parse_from(["webui", "build", "--shutdown-timeout", "1"]).is_err());
        Ok(())
    }

    #[test]
    fn allowed_hosts_are_opt_in_and_serve_only() -> Result<(), clap::Error> {
        let cli = Cli::try_parse_from([
            "webui",
            "serve",
            "--allowed-host",
            "dev.example:443",
            "--allowed-host",
            "project.example",
        ])?;
        let Some(Commands::Serve(serve)) = cli.command else {
            panic!("expected serve command");
        };
        assert_eq!(serve.allowed_hosts, ["dev.example:443", "project.example"]);
        assert!(Cli::try_parse_from(["webui", "build", "--allowed-host", "dev.example"]).is_err());
        Ok(())
    }

    #[test]
    fn i18n_subcommand_parses_required_flags() -> Result<(), clap::Error> {
        let cli = Cli::try_parse_from([
            "webui",
            "i18n",
            "--manifest",
            "dist/i18n-manifest.json",
            "--locale",
            "en",
            "--catalog",
            "locales/en.json",
            "--out",
            "dist/i18n/en",
        ])?;
        let Some(Commands::I18n(i18n)) = cli.command else {
            panic!("expected i18n command");
        };
        assert_eq!(
            i18n.manifest,
            std::path::Path::new("dist/i18n-manifest.json")
        );
        assert_eq!(i18n.locale, "en");
        assert_eq!(i18n.catalog, std::path::Path::new("locales/en.json"));
        assert_eq!(i18n.out, std::path::Path::new("dist/i18n/en"));
        assert!(Cli::try_parse_from(["webui", "i18n", "--locale", "en"]).is_err());
        Ok(())
    }

    #[test]
    fn serve_rejects_zero_port_before_startup() {
        assert!(Cli::try_parse_from(["webui", "serve", "--port", "0"]).is_err());
        assert!(Cli::try_parse_from([
            "webui",
            "serve",
            "--allowed-host",
            "project.example",
            "--port",
            "0"
        ])
        .is_err());
        assert!(Cli::try_parse_from(["webui", "serve", "--port", "1"]).is_ok());
        assert!(Cli::try_parse_from(["webui", "serve", "--port", "65535"]).is_ok());
    }
}
