//! Logging in and out, the own profile, accounts for others, and the key that
//! ties a Kobo to an account.

use std::sync::Arc;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use super::pages::{button, say};
use super::people::{self, ADMIN, GUEST, PASSWORD, PUBLIC_SHELVES, ROLES, SWITCHES, User};
use super::{Books, Me, Settings, kobo, languages, library, number};
use crate::html::esc;
use crate::http::{Form, Req, Res, Status};
use crate::web::{check, field, select};
use crate::{add, util};

impl Books {
    /// Whether the owner's rules let this mail address have an account.
    pub fn may_join(&self, mail: &str) -> Result<bool> {
        let sql = "SELECT ifnull(sum(allow = 1), 0) > 0 AND ifnull(sum(allow = 0), 0) = 0
                   FROM registration WHERE ? LIKE domain";
        let good = people::mail_address(mail).is_ok_and(|m| !m.is_empty() && !m.contains(','));
        Ok(good && self.db()?.query_row(sql, [mail.trim()], |r| r.get(0))?)
    }

    /// Makes a user for a new account, or says why not.
    pub fn newcomer(&self, name: &str, mail: &str, word: &str, admin: bool) -> Result<Result<i64, String>> {
        let mut user = fresh(&self.settings());
        user.name = name.trim().to_string();
        match people::mail_address(mail) {
            Ok(mail) => user.email = mail,
            Err(why) => return Ok(Err(why)),
        }
        if admin {
            user.role = ROLES.iter().fold(0, |all, r| all | r.0);
        }
        if let Some(why) = self.password(&mut user, word)? {
            return Ok(Err(why));
        }
        let db = self.db()?;
        if let Some(why) = save(&db, &mut user)? {
            return Ok(Err(why));
        }
        db.commit()?;
        Ok(Ok(user.id))
    }

    /// Sets a new password, or says what is wrong with it.
    fn password(&self, user: &mut User, new: &str) -> Result<Option<String>> {
        if let Err(wrong) = people::acceptable(&self.settings(), new) {
            return Ok(Some(wrong));
        }
        user.password = people::hashed(new)?;
        Ok(None)
    }

    /// The own account.
    pub fn profile(&self, req: &mut Req, me: &Me) -> Result<Res> {
        if me.user.guest() {
            bail!(Status(403));
        }
        let mut user = me.user.clone();
        let mut wrong = None;
        if req.is_post() {
            let form = req.form(256 << 10, &self.cache)?;
            if wrong.is_none() {
                wrong = self.take(&mut user, &form, me, true)?;
            }
            if wrong.is_none() {
                return Ok(say("/me", "Saved."));
            }
        }
        let db = self.db()?;
        let mut out = format!("<h1>{}</h1>", esc(&me.user.name));
        if let Some(wrong) = wrong {
            add!(out, "<p class=\"note bad\" role=\"alert\">{}</p>", esc(&wrong));
        }
        out += &self.form(&db, me, &user, true)?;
        out += &kobo_card(&db, req, me, &user)?;
        self.page(&db, req, me, "Profile", "me", &out)
    }

    /// Somebody else's account, for administrators. 0 is a new one.
    pub fn account(&self, req: &mut Req, me: &Me, id: i64) -> Result<Res> {
        me.need(ADMIN)?;
        let mut user = match id {
            0 => fresh(&me.set),
            id => people::user(&*self.db()?, id)?.ok_or(Status(404))?,
        };
        let title = if id == 0 { "New account".to_string() } else { user.name.clone() };
        let mut wrong = None;
        if req.is_post() {
            let form = req.form(256 << 10, &self.cache)?;
            let new = form.get("password");
            if !user.guest() && (id == 0 || !new.is_empty()) {
                wrong = self.password(&mut user, new)?;
            }
            if wrong.is_none() {
                wrong = self.take(&mut user, &form, me, false)?;
            }
            if wrong.is_none() {
                let to = if id == 0 { "/admin".into() } else { format!("/admin/user/{id}") };
                return Ok(say(to, "Saved."));
            }
        }
        let db = self.db()?;
        let mut out = format!("<h1>{}</h1>", esc(&title));
        if let Some(wrong) = wrong {
            add!(out, "<p class=\"note bad\" role=\"alert\">{}</p>", esc(&wrong));
        }
        out += &self.form(&db, me, &user, false)?;
        if id != 0 && !user.guest() {
            out += &kobo_card(&db, req, me, &user)?;
            if id != me.user.id {
                let ask = " data-ask=\"Delete this account with its shelves and reading positions?\"";
                out += &button(&format!("/admin/user/{id}/delete"), "danger", ask, "Delete account");
            }
        }
        self.page(&db, req, me, &title, "admin", &out)
    }

    pub fn delete_account(&self, me: &Me, id: i64) -> Result<Res> {
        me.need(ADMIN)?;
        let db = self.db()?;
        let user = people::user(&db, id)?.ok_or(Status(404))?;
        if user.guest() || id == me.user.id {
            bail!(Status(403));
        }
        for sql in [
            "DELETE FROM book_shelf_link WHERE shelf IN (SELECT id FROM shelf WHERE user_id = ?)",
            "DELETE FROM kobo_bookmark WHERE kobo_reading_state_id IN (SELECT id FROM kobo_reading_state WHERE user_id = ?)",
            "DELETE FROM kobo_statistics WHERE kobo_reading_state_id IN (SELECT id FROM kobo_reading_state WHERE user_id = ?)",
        ] {
            db.execute(sql, [id])?;
        }
        for table in [
            "shelf",
            "shelf_archive",
            "kobo_reading_state",
            "kobo_synced_books",
            "book_read_link",
            "archived_book",
            "bookmark",
            "downloads",
            "remote_auth_token",
            "user_session",
        ] {
            db.execute(&format!("DELETE FROM {table} WHERE user_id = ?"), [id])?;
        }
        db.execute("DELETE FROM user WHERE id = ?", [id])?;
        db.commit()?;
        Ok(say("/admin", &format!("The account of {} is gone.", user.name)))
    }

    /// Takes over what a form says about an account and keeps it, or says what
    /// is wrong. `own`: somebody's own profile, which has fewer fields.
    fn take(&self, user: &mut User, form: &Form, me: &Me, own: bool) -> Result<Option<String>> {
        let get = |n: &str| form.get(n).trim().to_string();
        if !user.guest() {
            match people::mail_address(&get("email")) {
                Ok(mail) if mail.is_empty() => return Ok(Some("The mail address is missing.".into())),
                Ok(mail) => user.email = mail,
                Err(wrong) => return Ok(Some(wrong)),
            }
        }
        user.language = match get("default_language") {
            code if languages::name(&code) != code => code,
            _ => "all".into(),
        };
        for (bit, _) in SWITCHES {
            user.sees = if form.has(&format!("show_{bit}")) { user.sees | bit } else { user.sees & !bit };
        }
        if !own {
            if !user.guest() && !get("name").is_empty() {
                user.name = get("name");
            }
            let was = user.may(ADMIN);
            for (bit, name, _) in ROLES {
                user.role = if form.has(name) { user.role | bit } else { user.role & !bit };
            }
            if user.guest() {
                user.role &= !(ADMIN | PASSWORD | PUBLIC_SHELVES);
            }
            if was && !user.may(ADMIN) {
                let all = people::users(&*self.db()?)?;
                if !all.iter().any(|u| u.id != user.id && u.may(ADMIN)) {
                    return Ok(Some("Somebody has to stay administrator.".into()));
                }
            }
            for (name, to) in [
                ("denied_tags", &mut user.denied_tags),
                ("allowed_tags", &mut user.allowed_tags),
                ("denied_values", &mut user.denied_values),
                ("allowed_values", &mut user.allowed_values),
            ] {
                if form.has(name) {
                    *to = names(form.get(name));
                }
            }
        }
        let db = self.db()?;
        let only = form.has("kobo_only_shelves_sync");
        if only && !user.only_shelves && user.id != 0 {
            kobo::only_shelves(&db, user.id)?;
        }
        user.only_shelves = only;
        if let Some(wrong) = save(&db, user)? {
            return Ok(Some(wrong));
        }
        if own && form.has("theme") {
            let me = Me::new(user.clone(), me.set.clone());
            people::remember(&db, &me, "look", "theme", &get("theme"))?;
        }
        db.commit()?;
        Ok(None)
    }

    fn form(&self, db: &Connection, me: &Me, user: &User, own: bool) -> Result<String> {
        let mut out =
            String::from("<form method=\"post\"><div class=\"card\"><h2>Account</h2><div class=\"fields\">");
        if !user.guest() {
            if !own {
                out += &field("name", "Name", &user.name, " maxlength=\"64\" autocomplete=\"off\" required");
            }
            out += &field(
                "email",
                "Mail address",
                &user.email,
                " type=\"email\" multiple autocomplete=\"email\" required",
            );
            if !own {
                let words = if user.id == 0 { "Password" } else { "New password" };
                out += &field("password", words, "", " type=\"password\" autocomplete=\"new-password\"");
            }
        }
        out += "</div></div><div class=\"card\"><h2>Look</h2><div class=\"fields\">";
        if own {
            let themes = [("", "Like the system"), ("light", "Light"), ("dark", "Dark")];
            let themes = themes.map(|t| (t.0.to_string(), t.1.to_string()));
            out += &select("theme", "Theme", user.view("look", "theme"), &themes);
        }
        let group = library::Group::of("language").expect("one of the groups");
        let codes = library::rows(db, "SELECT lang_code FROM languages ORDER BY 1", me, &[], |r| {
            r.get::<_, String>(0)
        })?;
        let mut spoken = vec![("all".to_string(), "All languages".to_string())];
        spoken.extend(codes.into_iter().map(|c| (c.clone(), group.label(&c))));
        out += &select("default_language", "Show books in", &user.language, &spoken);
        out += "</div><fieldset><legend>Lists</legend><div class=\"checks\">";
        for (bit, words) in SWITCHES {
            if user.guest()
                && matches!(bit, people::READ | people::ARCHIVED | people::DOWNLOADED | people::TABLE)
            {
                continue;
            }
            out += &check(&format!("show_{bit}"), words, user.sees & bit != 0);
        }
        out += "</div></fieldset></div>";
        if !own {
            out += "<div class=\"card\"><h2>Rights</h2><div class=\"checks\">";
            for (bit, name, words) in ROLES {
                if !(user.guest() && matches!(bit, ADMIN | PASSWORD | PUBLIC_SHELVES)) {
                    out += &check(name, words, user.may(bit));
                }
            }
            out += "</div><div class=\"fields\">";
            let many = " data-names=\"tags\" data-many";
            out += &field("allowed_tags", "Only books with one of these tags", &user.allowed_tags, many);
            out += &field("denied_tags", "No books with one of these tags", &user.denied_tags, many);
            if me.set.limited.is_some() {
                let name = library::columns(db, me)?.into_iter().find(|c| c.id == me.set.restricted_column);
                let name = name.map(|c| c.name).unwrap_or_default();
                out += &field(
                    "allowed_values",
                    &format!("Only books with one of these values in “{name}”"),
                    &user.allowed_values,
                    "",
                );
                out += &field(
                    "denied_values",
                    &format!("No books with one of these values in “{name}”"),
                    &user.denied_values,
                    "",
                );
            }
            out += "</div></div>";
        }
        if me.set.kobo && !user.guest() {
            out += "<div class=\"card\"><h2>What the Kobo gets</h2>";
            out += &check(
                "kobo_only_shelves_sync",
                "Only books on shelves marked for the Kobo",
                user.only_shelves,
            );
            out += "<p class=\"muted\">Switching this on moves all other books on the Kobo to the archive.</p></div>";
        }
        Ok(out + "<p><button class=\"main\">Save</button></p></form>")
    }

    /// Makes, deletes or refreshes the tie between a Kobo and an account.
    pub fn tie(self: &Arc<Self>, req: &Req, me: &Me, what: &str, user: Option<&str>) -> Result<Res> {
        let id = user.map_or(Ok(me.user.id), number)?;
        if me.user.guest() || (id != me.user.id && !me.user.may(ADMIN)) {
            bail!(Status(403));
        }
        let to = if id == me.user.id { "/me#kobo".to_string() } else { format!("/admin/user/{id}#kobo") };
        if !req.is_post() {
            return Ok(Res::redirect(to));
        }
        let db = self.db()?;
        people::user(&db, id)?.filter(|u| !u.guest()).ok_or(Status(404))?;
        let words = match what {
            "make" => {
                if token(&db, id)?.is_none() {
                    db.execute(
                        "INSERT INTO remote_auth_token (auth_token, user_id, verified, expiration, token_type)
                         VALUES (?, ?, 0, '9999-12-31 23:59:59.999999', 1)",
                        params![util::hex(&util::random::<16>()), id],
                    )?;
                }
                let sql = "SELECT book FROM data WHERE format = 'EPUB' AND book NOT IN
                           (SELECT book FROM data WHERE format = 'KEPUB') ORDER BY book";
                let books = library::rows(&db, sql, me, &[], |r| r.get(0))?;
                db.commit()?;
                drop(db);
                self.convert(books);
                return Ok(Res::redirect(to));
            }
            "drop" => {
                db.execute("DELETE FROM remote_auth_token WHERE user_id = ? AND token_type = 1", [id])?;
                "The Kobo is no longer connected."
            }
            _ => {
                db.execute("DELETE FROM kobo_synced_books WHERE user_id = ?", [id])?;
                "The Kobo gets all books again at its next sync."
            }
        };
        db.commit()?;
        Ok(say(to, words))
    }
}

/// An account as the settings want new ones.
fn fresh(set: &Settings) -> User {
    User {
        role: set.role & !GUEST,
        sees: set.sees,
        language: if set.language.is_empty() { "all".into() } else { set.language.clone() },
        denied_tags: set.denied_tags.clone(),
        allowed_tags: set.allowed_tags.clone(),
        denied_values: set.denied_values.clone(),
        allowed_values: set.allowed_values.clone(),
        views: serde_json::json!({}),
        ..User::default()
    }
}

/// "a, b,,a" → "a,b", as the old program keeps lists.
pub fn names(text: &str) -> String {
    let mut all: Vec<&str> = vec![];
    for n in text.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !all.contains(&n) {
            all.push(n);
        }
    }
    all.join(",")
}

/// Writes an account, a new one too, or says why not.
fn save(db: &Connection, u: &mut User) -> Result<Option<String>> {
    if u.name.is_empty() || u.name.chars().count() > 64 || u.name.chars().any(char::is_control) {
        return Ok(Some("The account needs a name of at most 64 letters.".into()));
    }
    let (name, mail) = (u.name.to_lowercase(), u.email.to_lowercase());
    for other in people::users(db)?.iter().filter(|o| o.id != u.id) {
        if other.name.to_lowercase() == name || (name == "guest" && !u.guest()) {
            return Ok(Some("There is an account of that name already.".into()));
        }
        if !mail.is_empty() && other.email.to_lowercase() == mail {
            return Ok(Some("There is an account with that mail address already.".into()));
        }
    }
    if u.id == 0 {
        db.execute(
            "INSERT INTO user (name, email, password, kindle_mail, locale, view_settings) VALUES (?, ?, ?, '', 'en', '{}')",
            params![u.name, u.email, u.password],
        )?;
        u.id = db.last_insert_rowid();
    }
    db.execute(
        "UPDATE user SET name = ?, email = ?, role = ?, password = ?, sidebar_view = ?, default_language = ?,
             denied_tags = ?, allowed_tags = ?, denied_column_value = ?, allowed_column_value = ?,
             kobo_only_shelves_sync = ? WHERE id = ?",
        params![
            u.name,
            u.email,
            u.role,
            u.password,
            u.sees,
            u.language,
            u.denied_tags,
            u.allowed_tags,
            u.denied_values,
            u.allowed_values,
            u.only_shelves,
            u.id
        ],
    )?;
    Ok(None)
}

fn token(db: &Connection, user: i64) -> Result<Option<String>> {
    let sql = "SELECT auth_token FROM remote_auth_token WHERE user_id = ? AND token_type = 1";
    Ok(db.query_row(sql, [user], |r| r.get(0)).optional()?)
}

/// How to connect a Kobo.
fn kobo_card(db: &Connection, req: &Req, me: &Me, user: &User) -> Result<String> {
    if !me.set.kobo {
        return Ok(String::new());
    }
    let id = user.id;
    let mut out = String::from("<div class=\"card\" id=\"kobo\"><h2>Kobo</h2>");
    match token(db, id)? {
        None => {
            out += "<p>A Kobo can sync with this library: books, shelves and reading positions.</p>";
            out += &button(&format!("/kobo_auth/generate_auth_token/{id}"), "main", "", "Connect a Kobo");
        }
        Some(token) => {
            add!(
                out,
                "<p>Connect the Kobo to a computer, open <code>.kobo/Kobo/Kobo eReader.conf</code> on it and write \
                 below <code>[OneStoreServices]</code>:</p><pre class=\"copy\">api_endpoint={}/kobo/{}</pre>\
                 <p class=\"muted\">Whoever knows this address can read as {}. Keep it to yourself.</p><div class=\"row\">",
                esc(&req.origin()),
                esc(&token),
                esc(&user.name)
            );
            out += &button(&format!("/ajax/fullsync/{id}"), "", "", "Send all books again");
            let ask = " data-ask=\"Disconnect the Kobo? It stops syncing until you give it a new address.\"";
            out += &button(&format!("/kobo_auth/deleteauthtoken/{id}"), "danger", ask, "Disconnect");
            out += "</div>";
        }
    }
    Ok(out + "</div>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_names() {
        assert_eq!(names(" Fiction, ,Crime,Fiction ,"), "Fiction,Crime");
        assert_eq!(names(""), "");
    }
}
