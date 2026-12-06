use super::InboxDisposition;

pub struct InboxAck<'a> {
    pub id: &'a str,
    pub lease: &'a str,
    pub disposition: InboxDisposition,
}
