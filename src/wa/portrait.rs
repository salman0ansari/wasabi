//! Contact and group previews are ephemeral. Only the SDK supplies the URL.
use super::*;
use std::io::Read;
use whatsapp_rust::{ProfilePictureRequest, ProfilePictureTarget, ProfilePictureType};

fn allowed(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.port().is_none()
            && u.username().is_empty()
            && u.password().is_none()
            && u.domain().is_some_and(|host| {
                host.ends_with(".whatsapp.net") || host.ends_with(".whatsapp.com")
            })
    })
}

pub(super) async fn fetch(client: &Client, address: &str) -> Option<Preview> {
    let jid = address.parse::<Jid>().ok()?;
    let target = if jid.server == Server::Group {
        ProfilePictureTarget::Group(&jid)
    } else if address.ends_with("@s.whatsapp.net") || address.ends_with("@lid") {
        ProfilePictureTarget::Contact(&jid)
    } else {
        return None;
    };
    let request = ProfilePictureRequest::new(target, ProfilePictureType::Preview)
        .timeout(Some(Duration::from_secs(6)));
    let url = client
        .pictures()
        .lookup(request)
        .await
        .ok()?
        .into_found()?
        .url;
    if !allowed(&url) {
        return None;
    }
    let http = client.http_client().clone();
    tokio::task::spawn_blocking(move || {
        const LIMIT: u64 = 512 * 1024;
        let reply = http
            .execute_streaming(whatsapp_rust::http::HttpRequest::get(url))
            .ok()?;
        if reply.status_code != 200 {
            return None;
        }
        let mut bytes = Vec::new();
        reply.body.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > LIMIT {
            return None;
        }
        let pixels = crate::media::decode(&bytes)?;
        Some(Preview::new(
            image::imageops::thumbnail(&pixels, 128, 128),
            false,
        ))
    })
    .await
    .ok()?
}

#[cfg(test)]
mod tests {
    #[test]
    fn restrict_portraits_to_https_on_whatsapp_hosts() {
        assert!(super::allowed("https://pps.whatsapp.net/image"));
        for url in [
            "https://example.org/a",
            "https://pps.whatsapp.net.example.org",
            "http://pps.whatsapp.net",
            "https://pps.whatsapp.net@localhost",
        ] {
            assert!(!super::allowed(url));
        }
    }
}
