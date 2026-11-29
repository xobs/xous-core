use String;
use crate::{CommonEnv, ShellCmdApi};

pub struct TelegramCmd {
    client: telegram::TelegramClient,
}

impl TelegramCmd {
    pub fn new(xns: &xous_names::XousNames) -> Self {
        Self { client: telegram::TelegramClient::new(xns).expect("Telegram service unavailable") }
    }

    fn text(result: Result<Vec<u8>, telegram::TelegramError>) -> String {
        match result {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) => format!("Telegram error: {:?}", error),
        }
    }
}

impl<'a> ShellCmdApi<'a> for TelegramCmd {
    cmd_api!(tg);

    fn process(&mut self, args: String, _env: &mut CommonEnv) -> Result<Option<String>, xous::Error> {
        let mut parts = args.trim().splitn(2, char::is_whitespace);
        let command = parts.next().unwrap_or("status");
        let input = parts.next().unwrap_or("").trim();
        let response = match command {
            "status" => Self::text(self.client.status()),
            "login" => Self::text(self.client.send_code(input)),
            "code" => Self::text(self.client.enter_code(input)),
            "password" => Self::text(self.client.enter_password(input)),
            "bot" => Self::text(self.client.bot_login(input)),
            "history" => Self::text(self.client.history()),
            "dialogs" | "chats" => Self::text(self.client.dialogs()),
            "contacts" => Self::text(self.client.contacts()),
            "open" => Self::text(self.client.open(input)),
            "send" => Self::text(self.client.send_message(input)),
            _ => "usage: tg status | login <phone> | code <code> | password <password> | bot <token> | dialogs | contacts | open <chat-number> | history | send <text>".into(),
        };
        Ok(Some(response))
    }
}
