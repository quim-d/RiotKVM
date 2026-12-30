//! «Instalar MCP»: comprueba si Claude Code y Codex tienen el MCP `riotkvm` y si apunta al `riotkvm-mcp` de esta
//! versión; si falta o apunta a otro, lo (re)instala con su propia orden (`claude mcp add -s user` / `codex mcp add`).
//! Todo corre en un hilo, con la shell de la persona como login (para encontrar `claude` y `codex` como en su terminal).

use std::process::Command;
use std::sync::mpsc::{channel, Receiver};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Client {
    Claude,
    Codex,
}

impl Client {
    pub const ALL: [Client; 2] = [Client::Claude, Client::Codex];
    pub fn label(self) -> &'static str {
        match self {
            Client::Claude => "Claude Code",
            Client::Codex => "Codex",
        }
    }
    fn cli(self) -> &'static str {
        match self {
            Client::Claude => "claude",
            Client::Codex => "codex",
        }
    }
    fn agent(self) -> &'static str {
        match self {
            Client::Claude => "Claude",
            Client::Codex => "Codex",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum State {
    Checking,
    /// No está `claude` / `codex` instalado.
    NoCli,
    /// El cliente existe pero no tiene el MCP `riotkvm`.
    Missing,
    /// Apunta a este `riotkvm-mcp`: al día.
    Ok,
    /// Apunta a otro `riotkvm-mcp` que existe (otra copia, quizá de otra versión).
    Other(String),
    /// Apunta a un fichero que ya no existe.
    Broken(String),
    Failed(String),
}

/// Orden en la shell de la persona (login), con su salida y código.
fn sh(cmd: &str) -> std::io::Result<(i32, String)> {
    let out = if cfg!(windows) {
        Command::new("cmd.exe").args(["/C", cmd]).output()?
    } else {
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
        Command::new(shell).args(["-l", "-c", cmd]).output()?
    };
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.code().unwrap_or(-1), text))
}

fn quote(s: &str) -> String {
    if cfg!(windows) {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// La ruta que dice `<cli> mcp get riotkvm` («Command: /ruta» en Claude Code, «command: /ruta» en Codex).
pub fn parse_command(out: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let l = l.trim();
        let (k, v) = l.split_once(':')?;
        (k.trim().eq_ignore_ascii_case("command")).then(|| v.trim().to_string()).filter(|v| !v.is_empty())
    })
}

fn same_file(a: &str, b: &str) -> bool {
    let canon = |p: &str| std::fs::canonicalize(p).ok();
    a == b || (canon(a).is_some() && canon(a) == canon(b))
}

pub fn check(c: Client, target: &str) -> State {
    let probe = if cfg!(windows) { format!("where {}", c.cli()) } else { format!("command -v {}", c.cli()) };
    match sh(&probe) {
        Ok((0, _)) => {}
        Ok(_) => return State::NoCli,
        Err(e) => return State::Failed(e.to_string()),
    }
    let (code, out) = match sh(&format!("{} mcp get riotkvm", c.cli())) {
        Ok(r) => r,
        Err(e) => return State::Failed(e.to_string()),
    };
    if code != 0 {
        return State::Missing;
    }
    match parse_command(&out) {
        None => State::Other("?".into()),
        Some(p) if same_file(&p, target) => State::Ok,
        Some(p) if std::path::Path::new(&p).exists() || !p.contains(std::path::MAIN_SEPARATOR) => State::Other(p),
        Some(p) => State::Broken(p),
    }
}

/// Orden para registrar `riotkvm` apuntando a `path`. En Claude Code el nombre va antes de `-e`: `-e` admite varios
/// valores y se comería el nombre.
pub fn add_cmd(c: Client, path: &str) -> String {
    match c {
        Client::Claude => format!("claude mcp add -s user riotkvm -e RIOTKVM_AGENT={} -- {}", c.agent(), quote(path)),
        Client::Codex => format!("codex mcp add riotkvm --env RIOTKVM_AGENT={} -- {}", c.agent(), quote(path)),
    }
}

/// Quita el `riotkvm` que hubiera y lo añade apuntando a `target`; si el alta falla, vuelve a poner el de antes
/// (`prev`), para no dejar a nadie sin MCP. Devuelve el estado tras volver a comprobar.
pub fn install(c: Client, target: &str, prev: Option<String>) -> State {
    let rm = match c {
        Client::Claude => "claude mcp remove riotkvm -s user",
        Client::Codex => "codex mcp remove riotkvm",
    };
    if prev.is_some() {
        let _ = sh(rm);
    }
    match sh(&add_cmd(c, target)) {
        Ok((0, _)) => check(c, target),
        other => {
            if let Some(p) = prev {
                let _ = sh(&add_cmd(c, &p));
            }
            let msg = match other {
                Ok((_, out)) => out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(crate::i18n::t("mcp.err_unknown")).trim().to_string(),
                Err(e) => e.to_string(),
            };
            State::Failed(msg)
        }
    }
}

/// Estado de los dos clientes, con las comprobaciones en segundo plano.
pub struct McpInst {
    pub target: String,
    pub states: [State; 2],
    rx: Option<Receiver<(usize, State)>>,
    tx: std::sync::mpsc::Sender<(usize, State)>,
    started: bool,
}

impl McpInst {
    pub fn new(target: String) -> McpInst {
        let (tx, rx) = channel();
        McpInst { target, states: [State::Checking, State::Checking], rx: Some(rx), tx, started: false }
    }

    fn run(&mut self, ctx: &eframe::egui::Context, i: usize, install: bool) {
        // lo que había (para reponerlo si el alta falla)
        let prev = match &self.states[i] {
            State::Other(p) | State::Broken(p) if p != "?" => Some(p.clone()),
            State::Ok => Some(self.target.clone()),
            _ => None,
        };
        self.states[i] = State::Checking;
        let (tx, target, c, ctx) = (self.tx.clone(), self.target.clone(), Client::ALL[i], ctx.clone());
        std::thread::spawn(move || {
            let s = if install { self::install(c, &target, prev) } else { check(c, &target) };
            let _ = tx.send((i, s));
            ctx.request_repaint();
        });
    }

    /// Primera comprobación (al abrir el cajón) y recogida de resultados.
    pub fn tick(&mut self, ctx: &eframe::egui::Context) {
        if !self.started {
            self.started = true;
            for i in 0..2 {
                self.run(ctx, i, false);
            }
        }
        if let Some(rx) = &self.rx {
            while let Ok((i, s)) = rx.try_recv() {
                self.states[i] = s;
            }
        }
    }

    pub fn check_all(&mut self, ctx: &eframe::egui::Context) {
        for i in 0..2 {
            self.run(ctx, i, false);
        }
    }

    pub fn install(&mut self, ctx: &eframe::egui::Context, i: usize) {
        self.run(ctx, i, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_la_ruta_de_claude_y_de_codex() {
        let claude = "riotkvm:\n  Scope: User config (available in all your projects)\n  Status: ✓ Connected\n  Type: stdio\n  Command: /Users/x/.local/bin/riotkvm-mcp\n  Environment:\n    RIOTKVM_AGENT=Claude\n";
        assert_eq!(parse_command(claude).as_deref(), Some("/Users/x/.local/bin/riotkvm-mcp"));
        let codex = "riotkvm\n  enabled: true\n  transport: stdio\n  command: /Applications/RiotKVM.app/Contents/MacOS/riotkvm-mcp\n  args: -\n";
        assert_eq!(parse_command(codex).as_deref(), Some("/Applications/RiotKVM.app/Contents/MacOS/riotkvm-mcp"));
        assert_eq!(parse_command("nada"), None);
    }

    #[test]
    fn el_nombre_va_antes_de_las_variables() {
        let c = add_cmd(Client::Claude, "/x/riotkvm-mcp");
        assert!(c.starts_with("claude mcp add -s user riotkvm -e RIOTKVM_AGENT=Claude -- "), "{c}");
        let c = add_cmd(Client::Codex, "/x/riotkvm-mcp");
        assert!(c.starts_with("codex mcp add riotkvm --env RIOTKVM_AGENT=Codex -- "), "{c}");
    }
}
