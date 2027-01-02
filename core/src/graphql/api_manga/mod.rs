pub mod chapter_mutation;
pub mod chapter_query;
pub mod manga_mutation;
pub mod manga_query;

use std::str::FromStr;

use async_graphql::Result;

pub(crate) fn parse_cursor<T: FromStr>(raw: &str) -> Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    raw.parse::<T>().map_err(|error| {
        crate::graphql::errors::with_source(format!("For input string: \"{raw}\""), error)
    })
}

#[cfg(test)]
mod tests;

pub use chapter_mutation::ChapterMutation;
pub use chapter_query::ChapterQuery;
pub use manga_mutation::MangaMutation;
pub use manga_query::MangaQuery;
