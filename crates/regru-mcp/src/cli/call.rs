use std::process::ExitCode;

use anyhow::anyhow;
use clap::Args;
use mcp_kit::call::{self, CallArgs, Session, TerminalIo};

use crate::cli::serve::{Caller, Setup};
use crate::profiles::{DEFAULT_PROFILE, PROFILE_ENV};

const CALL_HELP: &str = "\
Without TOOL, lists the tools the profile can use, with their access level. With TOOL and \
--schema, prints the input schema of the tool. Otherwise calls the tool and prints its result; \
the exit code is 1 when the tool returns an error.";

#[derive(Debug, Clone, Args)]
#[command(after_help = CALL_HELP)]
pub struct CallCommand {
    #[arg(long, env = PROFILE_ENV, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    #[command(flatten)]
    pub call: CallArgs,
}

pub async fn run(args: CallCommand) -> anyhow::Result<ExitCode> {
    let setup = Setup::start(&args.profile, Caller::Console)?;
    let outcome = call_with(setup, &args.call, &mut TerminalIo::default()).await?;
    Ok(ExitCode::from(outcome.exit_code()))
}

pub async fn call_with(
    setup: Setup,
    args: &CallArgs,
    io: &mut dyn call::CallIo,
) -> anyhow::Result<call::CallOutcome> {
    let session = Session::start(setup.server()?)
        .await
        .map_err(|err| anyhow!(err))?;
    let outcome = call::run(&session, args, io).await;
    session.close().await;
    outcome.map_err(|err| anyhow!(err))
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::sync::Arc;

    use clap::Parser;
    use mcp_kit::{AccessLevel, ProfileAccess};
    use regru_api::credentials::{
        CredentialStore, InMemoryStore, RegRu2Credentials, RegRuCredentials,
    };
    use regru_mcp_core::FakePresence;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::cli::serve::Endpoints;
    use crate::profiles::Profile;

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        call: CallCommand,
    }

    #[derive(Default)]
    struct BufferIo {
        out: Vec<u8>,
    }

    impl call::CallIo for BufferIo {
        fn out(&mut self) -> &mut dyn Write {
            &mut self.out
        }
        fn read_stdin(&mut self) -> io::Result<String> {
            Ok(String::new())
        }
        fn confirm(&mut self, _question: &str) -> io::Result<bool> {
            Ok(true)
        }
    }

    #[tokio::test]
    async fn call_executes_cloudvps_and_respects_presence_for_regru2() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/balance_data"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"balance": 42})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/regru2/zone/add_alias"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
            .expect(0)
            .mount(&server)
            .await;

        let store = Arc::new(InMemoryStore::new());
        store
            .save(
                "ci",
                &RegRuCredentials::new(
                    Some("tok-123".into()),
                    Some(RegRu2Credentials::new("u@example.com", "pw-123")),
                ),
            )
            .unwrap();
        let settings = Profile {
            access: ProfileAccess::new(AccessLevel::Write, Vec::new()),
            ..Profile::default()
        };
        let endpoints = Endpoints {
            cloudvps: server.uri(),
            regru2: format!("{}/api/regru2", server.uri()),
        };

        let setup_ok = Setup::load(
            "ci",
            &settings,
            Caller::Console,
            store.clone(),
            None,
            &endpoints,
            Arc::new(FakePresence::allow()),
        )
        .unwrap();
        let cmd = Wrapper::try_parse_from(["call", "cloudvps_get_balance_data"])
            .unwrap()
            .call;
        let mut io = BufferIo::default();
        let out = call_with(setup_ok, &cmd.call, &mut io).await.unwrap();
        assert_eq!(out.exit_code(), 0);
        assert!(String::from_utf8_lossy(&io.out).contains("42"));

        let setup_denied = Setup::load(
            "ci",
            &settings,
            Caller::Console,
            store,
            None,
            &endpoints,
            Arc::new(FakePresence::deny("nope")),
        )
        .unwrap();
        let cmd2 = Wrapper::try_parse_from([
            "call",
            "regru_zone_add_alias",
            "domain_name=example.com",
            "subdomain=@",
            "ipaddr=192.0.2.1",
        ])
        .unwrap()
        .call;
        let mut io2 = BufferIo::default();
        let out2 = call_with(setup_denied, &cmd2.call, &mut io2).await.unwrap();
        assert_eq!(out2.exit_code(), 1);
    }
}
