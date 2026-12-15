use super::*;

impl Store {
    pub(crate) async fn current_feed_status(
        &self,
        board: &str,
        id: &str,
    ) -> Result<Option<board_domain::issue_status::StatusDescriptor>> {
        let book = self.issue_book(board).await?;
        Ok(book.issues.get(id).map(|issue| (&issue.data.status).into()))
    }
}
