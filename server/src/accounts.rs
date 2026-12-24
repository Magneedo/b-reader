//! Who may come in. Only what others need to go on: the Library branch has the
//! real one.

/// Somebody who is signed in.
pub struct Me {
    pub id: i64,
    pub name: String,
    pub admin: bool,
    /// Their number among the readers of the library.
    pub books: Option<i64>,
    /// Their folder among the users of the feeds.
    pub feeds: Option<String>,
}
