//! Взаимодействие с пользователем в интерактивных командах (`auth login`, `connect`, `ui`).

use std::io::{self, BufRead, Write};

pub trait Ui {
    fn say(&mut self, line: &str);
    fn read_password(&mut self, prompt: &str) -> io::Result<String>;
    fn ask(&mut self, prompt: &str) -> io::Result<String>;
    fn confirm(&mut self, question: &str, default: bool) -> io::Result<bool>;
}

pub fn parse_yes_no(answer: &str, default: bool) -> Option<bool> {
    match answer.trim().to_ascii_lowercase().as_str() {
        "" => Some(default),
        "y" | "yes" => Some(true),
        "n" | "no" => Some(false),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct TerminalUi;

impl Ui for TerminalUi {
    fn say(&mut self, line: &str) {
        println!("{line}");
    }

    fn read_password(&mut self, prompt: &str) -> io::Result<String> {
        rpassword::prompt_password(prompt)
    }

    fn ask(&mut self, prompt: &str) -> io::Result<String> {
        print!("{prompt}");
        io::stdout().flush()?;
        let mut answer = String::new();
        if io::stdin().lock().read_line(&mut answer)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "no answer on stdin",
            ));
        }
        Ok(answer.trim().to_owned())
    }

    fn confirm(&mut self, question: &str, default: bool) -> io::Result<bool> {
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        loop {
            print!("{question} {hint} ");
            io::stdout().flush()?;
            let mut answer = String::new();
            if io::stdin().lock().read_line(&mut answer)? == 0 {
                println!();
                return Ok(false);
            }
            match parse_yes_no(&answer, default) {
                Some(value) => return Ok(value),
                None => println!("Please answer y or n."),
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct CaptureUi {
    pub lines: Vec<String>,
}

impl Ui for CaptureUi {
    fn say(&mut self, line: &str) {
        self.lines.push(line.to_owned());
    }

    fn read_password(&mut self, _prompt: &str) -> io::Result<String> {
        Err(io::Error::other("password input is not available here"))
    }

    fn ask(&mut self, _prompt: &str) -> io::Result<String> {
        Err(io::Error::other("input is not available here"))
    }

    fn confirm(&mut self, _question: &str, _default: bool) -> io::Result<bool> {
        Ok(false)
    }
}

#[cfg(test)]
pub mod testing {
    use std::collections::VecDeque;

    use super::*;

    #[derive(Debug, Default)]
    pub struct ScriptedUi {
        pub passwords: VecDeque<String>,
        pub inputs: VecDeque<String>,
        pub answers: VecDeque<bool>,
        pub output: Vec<String>,
        pub questions: Vec<String>,
        pub prompts: Vec<String>,
    }

    impl Ui for ScriptedUi {
        fn say(&mut self, line: &str) {
            self.output.push(line.to_owned());
        }

        fn read_password(&mut self, prompt: &str) -> io::Result<String> {
            self.prompts.push(prompt.to_owned());
            self.passwords
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no scripted password"))
        }

        fn ask(&mut self, prompt: &str) -> io::Result<String> {
            self.prompts.push(prompt.to_owned());
            self.inputs
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no scripted input"))
        }

        fn confirm(&mut self, question: &str, _default: bool) -> io::Result<bool> {
            self.questions.push(question.to_owned());
            Ok(self.answers.pop_front().unwrap_or(false))
        }
    }
}
