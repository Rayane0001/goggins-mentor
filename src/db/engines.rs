//! Engine cooldowns, role chains and settings.

use super::*;

impl Db {
    /// Return whether `engine` is currently in cooldown.
    pub fn cooling(&self, engine: &str) -> anyhow::Result<bool> {
        let until: Option<i64> = self
            .conn
            .query_row(
                "SELECT until FROM cooldowns WHERE engine = ?1",
                [engine],
                |r| r.get(0),
            )
            .optional()?;
        Ok(until.is_some_and(|u| u > now()))
    }

    /// Put `engine` in cooldown for `secs` seconds from now.
    pub fn cool(&self, engine: &str, secs: u64) -> anyhow::Result<()> {
        let until = now().saturating_add(i64::try_from(secs).unwrap_or(i64::MAX));
        self.conn.execute(
            "INSERT INTO cooldowns (engine, until) VALUES (?1, ?2)
             ON CONFLICT (engine) DO UPDATE SET until = excluded.until",
            params![engine, until],
        )?;
        Ok(())
    }

    /// The engine chain of `role`, or its default when the user never set one.
    pub fn chain(&self, role: &str) -> anyhow::Result<Vec<Engine>> {
        let spec = settings::role(role).with_context(|| format!("unknown role {role}"))?;
        let stored: Option<String> = self
            .conn
            .query_row(
                "SELECT chain FROM role_engines WHERE role = ?1",
                [role],
                |r| r.get(0),
            )
            .optional()?;
        match stored {
            Some(json) => {
                serde_json::from_str(&json).with_context(|| format!("reading {role} chain"))
            }
            None => Ok(spec.default_chain()),
        }
    }

    pub fn settings(&self) -> anyhow::Result<Settings> {
        let roles = settings::ROLES.iter().map(|spec| {
            Ok(RoleChain {
                role: spec.role.into(),
                chain: self.chain(spec.role)?,
            })
        });
        Ok(Settings {
            roles: roles.collect::<anyhow::Result<_>>()?,
        })
    }

    /// Store already validated settings, all roles at once.
    pub fn save_settings(&self, s: &Settings) -> anyhow::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for rc in &s.roles {
            tx.execute(
                "INSERT INTO role_engines (role, chain) VALUES (?1, ?2)
                 ON CONFLICT (role) DO UPDATE SET chain = excluded.chain",
                params![rc.role, serde_json::to_string(&rc.chain)?],
            )?;
        }
        Ok(tx.commit()?)
    }
}
