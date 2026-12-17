//! macOS observers on the main thread's run loop (SYS-43..45, SYS-48).
//!
//! Observers only stamp the notification (SCR-1), turn it into a `PlayerEvent` and send it
//! to the worker; no other work happens on this thread. The exception is `--dump-events`,
//! a diagnostic mode that also logs every `userInfo` key with its value and class.

use std::ptr::NonNull;
use std::sync::mpsc::Sender;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSDictionary, NSDistributedNotificationCenter, NSNotification, NSNumber, NSObjectProtocol,
    NSRunLoop, NSString,
};

use crate::clock;
use crate::info;
use crate::scrobble::{PlayerEvent, TrackInfo};
use crate::worker::{Msg, Stamped};

const PLAYER_INFO: &str = "com.apple.Music.playerInfo";
const MUSIC_BUNDLE_ID: &str = "com.apple.Music";

/// Registers the observers and runs the main run loop forever.
pub fn run(_mtm: MainThreadMarker, tx: Sender<Msg>, dump_events: bool) -> ! {
    // The observer tokens must stay alive for as long as the run loop runs.
    let _observers = register(tx, dump_events);
    info!("listening for Apple Music events");
    NSRunLoop::currentRunLoop().run();
    // `run` returns only if no input sources are attached, which our observers prevent.
    unreachable!("main run loop exited");
}

type Observer = Retained<ProtocolObject<dyn NSObjectProtocol>>;

fn register(tx: Sender<Msg>, dump_events: bool) -> Vec<Observer> {
    let distributed = NSDistributedNotificationCenter::defaultCenter();
    let workspace_center = NSWorkspace::sharedWorkspace().notificationCenter();

    let player_info = {
        let tx = tx.clone();
        RcBlock::new(move |n: NonNull<NSNotification>| {
            let (mono, wall) = (clock::mono_now(), clock::wall_now());
            let n = unsafe { n.as_ref() };
            if dump_events && let Some(info) = n.userInfo() {
                dump(&info);
            }
            let msg = match parse_player_info(n) {
                Ok(event) => Msg::Event(Stamped { event, mono, wall }),
                Err(reason) => Msg::Ignored(reason),
            };
            send(&tx, msg);
        })
    };
    let simple = |event: PlayerEvent| {
        let tx = tx.clone();
        RcBlock::new(move |_n: NonNull<NSNotification>| send(&tx, stamp(event.clone())))
    };
    let will_sleep = simple(PlayerEvent::Sleep);
    let did_wake = simple(PlayerEvent::Wake);
    let did_terminate = {
        let tx = tx.clone();
        RcBlock::new(move |n: NonNull<NSNotification>| {
            let msg = stamp(PlayerEvent::MusicQuit);
            if is_music(unsafe { n.as_ref() }) {
                send(&tx, msg);
            }
        })
    };

    let name = NSString::from_str(PLAYER_INFO);
    // SAFETY: no `object` filter is given, and the blocks are 'static and only send on a
    // channel, so they are safe to call from the main thread's run loop (queue `None` =
    // the posting thread, which for these centres is the thread that registered).
    unsafe {
        vec![
            distributed.addObserverForName_object_queue_usingBlock(
                Some(&name),
                None,
                None,
                &player_info,
            ),
            workspace_center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceWillSleepNotification),
                None,
                None,
                &will_sleep,
            ),
            workspace_center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidWakeNotification),
                None,
                None,
                &did_wake,
            ),
            workspace_center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidTerminateApplicationNotification),
                None,
                None,
                &did_terminate,
            ),
        ]
    }
}

fn stamp(event: PlayerEvent) -> Msg {
    Msg::Event(Stamped {
        event,
        mono: clock::mono_now(),
        wall: clock::wall_now(),
    })
}

/// The worker only stops if it died; exit so launchd restarts the daemon (SYS-47).
fn send(tx: &Sender<Msg>, msg: Msg) {
    if tx.send(msg).is_err() {
        std::process::exit(1);
    }
}

/// SCR-3, SCR-4: typed lookups; an unknown or missing state is not an event.
fn parse_player_info(n: &NSNotification) -> Result<PlayerEvent, String> {
    let Some(info) = n.userInfo() else {
        return Err("playerInfo without userInfo".into());
    };
    let track = || TrackInfo {
        name: string_value(&info, "Name"),
        artist: string_value(&info, "Artist"),
        album: string_value(&info, "Album"),
        duration_ms: number_value(&info, "Total Time")
            .filter(|&ms| ms >= 0)
            .map(|ms| ms as u64),
    };
    match string_value(&info, "Player State").as_deref() {
        Some("Playing") => Ok(PlayerEvent::Playing(track())),
        Some("Paused") => Ok(PlayerEvent::Paused(track())),
        Some("Stopped") => Ok(PlayerEvent::Stopped),
        other => Err(format!("playerInfo with Player State {other:?}")),
    }
}

fn is_music(n: &NSNotification) -> bool {
    let Some(info) = n.userInfo() else {
        return false;
    };
    let key: &AnyObject = unsafe { NSWorkspaceApplicationKey };
    let bundle_id = info
        .objectForKey(key)
        .and_then(|app| {
            app.downcast_ref::<NSRunningApplication>()
                .and_then(|app| app.bundleIdentifier())
        })
        .map(|id| id.to_string());
    bundle_id.as_deref() == Some(MUSIC_BUNDLE_ID)
}

fn dump(info: &NSDictionary) {
    let (keys, values) = info.to_vecs();
    let mut entries: Vec<(String, String, String)> = keys
        .iter()
        .zip(values.iter())
        .map(|(k, v)| {
            let (_, key) = describe(k);
            let (class, value) = describe(v);
            (key, class, value)
        })
        .collect();
    entries.sort();
    info!("event: playerInfo ({} keys)", entries.len());
    for (key, class, value) in entries {
        info!("  {key} = {value} ({class})");
    }
}

/// Returns the object's runtime class name and a readable rendering of its value.
fn describe(obj: &AnyObject) -> (String, String) {
    let class = obj.class().name().to_string_lossy().into_owned();
    let value = if let Some(s) = obj.downcast_ref::<NSString>() {
        format!("{:?}", s.to_string())
    } else if let Some(n) = obj.downcast_ref::<NSNumber>() {
        n.stringValue().to_string()
    } else {
        // SAFETY: every NSObject responds to `description`, which returns an NSString.
        let d: Retained<NSString> = unsafe { msg_send![obj, description] };
        d.to_string()
    };
    (class, value)
}

/// Typed lookup (SCR-3): a value that is not an `NSString` counts as absent.
fn string_value(info: &NSDictionary, key: &str) -> Option<String> {
    let key = NSString::from_str(key);
    let value = info.objectForKey(&key)?;
    value.downcast_ref::<NSString>().map(|s| s.to_string())
}

/// Typed lookup (SCR-3): a value that is not an `NSNumber` counts as absent.
fn number_value(info: &NSDictionary, key: &str) -> Option<i64> {
    let key = NSString::from_str(key);
    let value = info.objectForKey(&key)?;
    value.downcast_ref::<NSNumber>().map(|n| n.longLongValue())
}
