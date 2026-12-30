//! Órdenes de un agente (socket local) sobre el enlace de la sesión.

use super::{AgentCmd, AgentOp, Cmd};
use crate::error::Error;
use crate::input::Kvm;
use std::sync::atomic::Ordering;

/// Sin enlace: al agente se le dice (lo que envió sin esperar no puede darse por hecho).
pub(super) fn refuse_agent(batch: Vec<Cmd>, err: &mut Option<Error>, active: &mut bool) {
    for c in batch {
        if let Cmd::Agent(a) = c {
            if let AgentOp::Send(_) = a.op {
                *active = true;
                err.get_or_insert(Error::Transport("sin enlace con el dongle".into()));
            } else if !matches!(a.op, AgentOp::Release) {
                *active = false;
                a.op.refuse(err.take().unwrap_or_else(|| Error::Transport("sin enlace con el dongle".into())));
            }
        }
    }
}

/// Orden de un agente sobre el enlace de la sesión. `err`: primer error de sus envíos sin espera.
pub(super) fn agent_run(k: &mut Kvm, c: AgentCmd, err: &mut Option<Error>, active: &mut bool) {
    let stale = c.epoch.0.load(Ordering::SeqCst) != c.epoch.1;
    let lost = || Error::Paused("la persona ha tomado el control en la ventana de RiotKVM: lo pendiente se ha descartado".into());
    match c.op {
        AgentOp::Send(line) => {
            *active = true;
            if stale {
                err.get_or_insert(lost());
            } else if err.is_none() {
                if let Err(e) = k.t.send(&line, false) {
                    *err = Some(e);
                }
            }
        }
        AgentOp::Ask(line, r) => {
            let res = match err.take() {
                Some(e) => Err(e),
                None if stale => Err(lost()),
                None => k.t.send(&line, true).map(|v| v.unwrap_or_default()),
            };
            let _ = r.send(res);
        }
        // lo ya enviado se confirma aunque acabe de perder el control
        AgentOp::Flush(r) => {
            let res = k.t.flush();
            *active = false;
            let _ = r.send(err.take().map_or(res, Err));
        }
        AgentOp::Confirm(r) => {
            let res = k.t.confirm();
            *active = false;
            let _ = r.send(err.take().map_or(res, Err));
        }
        AgentOp::Ping(r) => {
            let _ = r.send(k.t.ping());
        }
        AgentOp::Release => {
            *err = None;
            *active = false;
            // si la persona ya manda, lo del agente se soltó al quitarle el control
            if !stale {
                let _ = k.t.confirm().and_then(|_| k.t.send("kall", false));
            }
        }
    }
}

