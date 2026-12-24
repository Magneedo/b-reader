//! Logging in and out, the own profile, accounts for others, and the key that
//! ties a Kobo to an account.

use std::sync::Arc;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use super::pages::{self, button, local, say};
use super::people::{self, ADMIN, GUEST, PASSWORD, PUBLIC_SHELVES, ROLES, SWITCHES, User};
use super::{Books, Me, Settings, kobo, languages, library, number};
use crate::html::{self, Page, esc};
use crate::http::{Form, Req, Res, Status};
use crate::{add, util};

/// Days a login lasts when it should stay.
const LONG: i64 = 365;

/// A form's field with its words.
pub fn field(name: &str, words: &str, value: &str, more: &str) -> String {
    let value = if value.is_empty() { String::new() } else { format!(" value=\"{}\"", esc(value)) };
    format!("<label><span>{}</span><input name=\"{name}\"{value}{more}></label>", esc(words))
}

pub fn check(name: &str, words: &str, on: bool) -> String {
    let on = if on { " checked" } else { "" };
    let words = esc(words);
    format!(
        "<label class=\"check\"><input type=\"checkbox\" name=\"{name}\"{on}><span>{words}</span></label>"
    )
}

/// Choices: value and words.
pub fn select(name: &str, words: &str, now: &str, all: &[(String, String)]) -> String {
    let mut out = format!("<label><span>{}</span><select name=\"{name}\">", esc(words));
    for (value, words) in all {
        let on = if value == now { " selected" } else { "" };
        add!(out, "<option value=\"{}\"{on}>{}</option>", esc(value), esc(words));
    }
    out + "</select></label>"
}

impl Books {
    /// A page without the lists, for whoever is not logged in.
    fn alone(&self, title: &str, wrong: &str, body: &str) -> Res {
        let set = self.settings();
        let mut all = format!("<h1>{title}</h1>");
        if !wrong.is_empty() {
            add!(all, "<p class=\"note bad\" role=\"alert\">{}</p>", esc(wrong));
        }
        all += body;
        let head = html::links(&pages::FILES) + "<link rel=\"icon\" href=\"/favicon.ico\">";
        let page =
            Page { app: set.title(), title, head: &head, class: "alone", body: &all, ..Page::default() };
        Res::html(page.render()).with("Cache-Control", "no-store")
    }

    /// Lets somebody in; `long` keeps it so when the browser closes.
    fn enter(&self, res: Res, user: &User, long: bool) -> Res {
        let days = if long { LONG } else { 2 };
        let cookie = self.keeper.seal(&format!("{} {}", user.id, user.mark()), days);
        res.cookie("books", &cookie, long.then_some(days))
    }

    pub fn login(&self, req: &mut Req, me: Option<&Me>) -> Result<Res> {
        let (mut name, mut wrong, mut code) = (String::new(), "", 200);
        let mut next = local(&req.arg("next").unwrap_or_default()).to_string();
        if req.is_post() {
            let form = req.form(64 << 10, &self.cache)?;
            (name, next) = (form.get("username").trim().to_string(), local(form.get("next")).to_string());
            let user = people::named(&*self.db()?, &name)?.filter(|u| !u.guest());
            match (self.right(user.as_ref(), form.get("password"), req.from()), user) {
                (Ok(true), Some(user)) => {
                    return Ok(self.enter(Res::redirect(next), &user, form.has("remember_me")));
                }
                (Err(e), _) if e.downcast_ref::<Status>().is_some_and(|s| s.0 == 429) => {
                    (wrong, code) = ("Too many wrong passwords. Wait ten minutes.", 429);
                }
                (Err(e), _) => return Err(e),
                _ => (wrong, code) = ("Wrong name or password.", 401),
            }
        } else if me.is_some_and(|m| !m.user.guest()) {
            return Ok(Res::redirect(next));
        }
        let mut body = format!(
            "<form method=\"post\" action=\"/login\" class=\"card\"><input type=\"hidden\" name=\"next\" value=\"{}\">",
            esc(&next)
        );
        let focus = if name.is_empty() { " autofocus" } else { "" };
        body += &field(
            "username",
            "Name",
            &name,
            &format!(" autocomplete=\"username\" autocapitalize=\"none\" required{focus}"),
        );
        let focus = if name.is_empty() { "" } else { " autofocus" };
        body += &field(
            "password",
            "Password",
            "",
            &format!(" type=\"password\" autocomplete=\"current-password\" required{focus}"),
        );
        body += &check("remember_me", "Stay logged in", true);
        body += "<p><button class=\"main\">Log in</button></p></form>";
        if self.settings().registration {
            body += "<p>No account yet? <a href=\"/register\">Make one</a>.</p>";
        }
        Ok(self.alone("Log in", wrong, &body).code(code))
    }

    pub fn logout(&self, req: &Req) -> Res {
        // A link on another site must not log anybody out.
        let res = Res::redirect("/");
        if req.own() { res.cookie("books", "", Some(0)) } else { res }
    }

    /// Visitors make their own account, if the owner lets them.
    pub fn register(&self, req: &mut Req) -> Result<Res> {
        let set = self.settings();
        if !set.registration {
            bail!(Status(404));
        }
        let mut user = fresh(&set);
        let mut wrong = String::new();
        if req.is_post() {
            let form = req.form(64 << 10, &self.cache)?;
            let db = self.db()?;
            user.name = form.get("name").trim().to_string();
            let mail = people::mail_address(form.get("email"));
            wrong = match mail {
                Err(e) => e,
                Ok(mail) if mail.is_empty() || mail.contains(',') || !welcome(&db, &mail)? => {
                    "Accounts are not open to this mail address.".into()
                }
                Ok(mail) => {
                    user.email = mail;
                    match self.password(&mut user, form.get("password"))? {
                        Some(e) => e,
                        None => save(&db, &mut user)?.unwrap_or_default(),
                    }
                }
            };
            if wrong.is_empty() {
                db.commit()?;
                eprintln!("<5>new account {}", user.id);
                return Ok(self.enter(say("/", "Welcome!"), &user, true));
            }
        }
        let mut body = String::from("<form method=\"post\" class=\"card\">");
        body += &field(
            "name",
            "Name",
            &user.name,
            " autocomplete=\"username\" maxlength=\"64\" required autofocus",
        );
        body +=
            &field("email", "Mail address", &user.email, " type=\"email\" autocomplete=\"email\" required");
        body +=
            &field("password", "Password", "", " type=\"password\" autocomplete=\"new-password\" required");
        body += "<p><button class=\"main\">Make account</button></p></form><p><a href=\"/login\">Log in instead</a></p>";
        Ok(self.alone("New account", &wrong, &body))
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
            let new = form.get("password");
            if !new.is_empty() {
                if !user.may(PASSWORD) && !user.may(ADMIN) {
                    bail!(Status(403));
                }
                wrong = match self.right(Some(&me.user), form.get("current"), req.from())? {
                    true => self.password(&mut user, new)?,
                    false => Some("The current password is wrong.".into()),
                };
            }
            if wrong.is_none() {
                wrong = self.take(&mut user, &form, me, true)?;
            }
            if wrong.is_none() {
                return Ok(self.enter(say("/me", "Saved."), &user, true));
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
                let res = say(to, "Saved.");
                return Ok(if id == me.user.id { self.enter(res, &user, true) } else { res });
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
            } else if user.may(PASSWORD) || user.may(ADMIN) {
                out += &field(
                    "password",
                    "New password",
                    "",
                    " type=\"password\" autocomplete=\"new-password\"",
                );
                out += &field(
                    "current",
                    "Current password, to change it",
                    "",
                    " type=\"password\" autocomplete=\"current-password\"",
                );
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

/// Whether the owner's rules let this mail address have an account.
fn welcome(db: &Connection, mail: &str) -> Result<bool> {
    let sql = "SELECT ifnull(sum(allow = 1), 0) > 0 AND ifnull(sum(allow = 0), 0) = 0
               FROM registration WHERE ? LIKE domain";
    Ok(db.query_row(sql, [mail], |r| r.get(0))?)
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
