//! The pictures of a call with several people. They all arrive in one stream,
//! each naming its sender, and are decoded one decoder to a person.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;

use whatsapp_rust::async_channel;
use whatsapp_rust::voip::VideoFrame;

use super::picture::{Event, Picture, lock};

/// Each picture is a program of its own, so there is an end to them. Someone
/// sharing their screen takes the place of someone who isn't.
pub const MOST: usize = 9;
const QUEUE: usize = 64;

/// What to do for a person whose first picture came: call the function with
/// everything their decoder says.
type Open = dyn Fn(&str) -> Box<dyn Fn(Event) + Send + Sync> + Send;
/// Told of a person whose picture made room for another's.
type Gone = dyn Fn(&str) + Send;

struct Tile {
    picture: Picture,
    sharing: bool,
}

#[derive(Default)]
struct Tiles {
    open: HashMap<String, Tile>,
    sharing: Vec<String>,
}

/// Dropping it stops every decoder.
pub struct Wall {
    tiles: Arc<Mutex<Tiles>>,
    input: async_channel::Sender<VideoFrame>,
}

impl Wall {
    /// `open` is told who has a picture now, `keyframe` that one is needed.
    pub fn start(open: Box<Open>, gone: Box<Gone>, keyframe: impl Fn() + Send + 'static) -> Wall {
        let tiles: Arc<Mutex<Tiles>> = Default::default();
        let (input, incoming) = async_channel::bounded::<VideoFrame>(QUEUE);
        let shown = tiles.clone();
        thread::spawn(move || {
            while let Ok(frame) = incoming.recv_blocking() {
                let Some(id) = frame.sender.as_ref().map(|s| s.to_non_ad_string()) else {
                    continue;
                };
                let mut tiles = lock(&shown);
                if !tiles.open.contains_key(&id) {
                    // Nothing can be shown until there is a whole picture, and
                    // what trails after a camera went off must not bring it back.
                    if !frame.keyframe {
                        drop(tiles);
                        keyframe();
                        continue;
                    }
                    let sharing = tiles.sharing.contains(&id);
                    match tiles.make_room(sharing) {
                        None => continue,
                        Some(None) => {}
                        Some(Some(other)) => gone(&other),
                    }
                    let picture = Picture::start(open(&id));
                    tiles.open.insert(id.clone(), Tile { picture, sharing });
                }
                let _ = tiles.open[&id].picture.sink().try_send(frame);
            }
        });
        Wall { tiles, input }
    }

    /// Where the call puts everyone's access units.
    pub fn sink(&self) -> async_channel::Sender<VideoFrame> {
        self.input.clone()
    }

    /// This person's picture is over.
    pub fn close(&self, id: &str) {
        lock(&self.tiles).open.remove(id);
    }

    /// Who is in the call, and who of them shares a screen. The others'
    /// decoders end. Returns those who had one.
    pub fn keep(&self, here: &[String], sharing: Vec<String>) -> Vec<String> {
        let mut tiles = lock(&self.tiles);
        let gone: Vec<String> = tiles
            .open
            .keys()
            .filter(|id| !here.contains(id))
            .cloned()
            .collect();
        for id in &gone {
            tiles.open.remove(id);
        }
        for (id, tile) in &mut tiles.open {
            tile.sharing = sharing.contains(id);
        }
        tiles.sharing = sharing;
        gone
    }
}

impl Tiles {
    /// None if no more may be opened. For a screen another's is closed if
    /// need be, and named.
    fn make_room(&mut self, sharing: bool) -> Option<Option<String>> {
        if self.open.len() < MOST {
            return Some(None);
        }
        let other = sharing
            .then(|| self.open.iter().find(|(_, t)| !t.sharing))
            .flatten()
            .map(|(id, _)| id.clone())?;
        self.open.remove(&other);
        Some(Some(other))
    }
}

impl Drop for Wall {
    fn drop(&mut self) {
        self.input.close();
        lock(&self.tiles).open.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(who: &str, keyframe: bool) -> VideoFrame {
        VideoFrame::builder()
            .data(vec![0, 0, 0, 1, 0x65])
            .keyframe(keyframe)
            .orientation(0)
            .sender(who.parse().unwrap())
            .timestamp(0)
            .generation(0)
            .build()
    }

    /// Wait for the wall's own thread to get there.
    fn until(what: impl Fn() -> bool) {
        for _ in 0..500 {
            if what() {
                return;
            }
            thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("it never came to that");
    }

    #[test]
    fn everyone_has_a_decoder_up_to_a_limit_and_a_screen_makes_room() {
        let asked = Arc::new(Mutex::new(0));
        let gone: Arc<Mutex<Vec<String>>> = Default::default();
        let (count, left) = (asked.clone(), gone.clone());
        let wall = Wall::start(
            Box::new(|_| Box::new(|_| {})),
            Box::new(move |id| lock(&left).push(id.to_owned())),
            move || *lock(&count) += 1,
        );
        let open = || lock(&wall.tiles).open.len();
        let send = |who: &str, key| wall.sink().try_send(frame(who, key)).unwrap();

        // No picture can start from the middle of one.
        send("1@lid", false);
        until(|| *lock(&asked) == 1);
        assert_eq!(open(), 0);

        let ids: Vec<String> = (1..=MOST + 1).map(|n| format!("{n}@lid")).collect();
        for id in &ids {
            send(id, true);
        }
        until(|| open() == MOST);
        // Two devices of one person are one person.
        send("1:4@lid", true);
        until(|| wall.input.is_empty());
        assert_eq!(open(), MOST);
        assert!(lock(&gone).is_empty());

        let last = ids.last().unwrap().clone();
        wall.keep(&ids, vec![last.clone()]);
        send(&last, true);
        until(|| lock(&wall.tiles).open.contains_key(&last));
        assert_eq!(open(), MOST);
        assert_eq!(lock(&gone).len(), 1);

        // Those who left take their decoders along.
        assert_eq!(wall.keep(&[last], vec![]).len(), MOST - 1);
        assert_eq!(open(), 1);
    }
}
