//! macOS observers on the main thread's run loop (SYS-43..45, SYS-48).
//!
//! M0: events are only logged. `--dump-events` logs every `userInfo` key with its value
//! and Objective-C class, to answer Q-1..Q-5.

use std::ptr::NonNull;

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

use crate::{debug, info};

const PLAYER_INFO: &str = "com.apple.Music.playerInfo";
const MUSIC_BUNDLE_ID: &str = "com.apple.Music";

/// Registers the observers and runs the main run loop forever.
pub fn run(_mtm: MainThreadMarker, dump_events: bool) -> ! {
    // The observer tokens must stay alive for as long as the run loop runs.
    let _observers = register(dump_events);
    info!("listening for Apple Music events");
    NSRunLoop::currentRunLoop().run();
    // `run` returns only if no input sources are attached, which our observers prevent.
    unreachable!("main run loop exited");
}

fn register(dump_events: bool) -> Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>> {
    let distributed = NSDistributedNotificationCenter::defaultCenter();
    let workspace_center = NSWorkspace::sharedWorkspace().notificationCenter();

    let player_info = RcBlock::new(move |n: NonNull<NSNotification>| {
        on_player_info(unsafe { n.as_ref() }, dump_events)
    });
    let will_sleep = RcBlock::new(move |_n: NonNull<NSNotification>| {
        info!("event: system will sleep");
    });
    let did_wake = RcBlock::new(move |_n: NonNull<NSNotification>| {
        info!("event: system did wake");
    });
    let did_terminate =
        RcBlock::new(move |n: NonNull<NSNotification>| on_app_terminated(unsafe { n.as_ref() }));

    let name = NSString::from_str(PLAYER_INFO);
    // SAFETY: no `object` filter is given, and the blocks are 'static and only log, so they
    // are safe to call from the run loop of the main thread (queue `None` = posting thread).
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

fn on_player_info(n: &NSNotification, dump_events: bool) {
    let Some(info) = n.userInfo() else {
        info!("event: playerInfo without userInfo");
        return;
    };
    if dump_events {
        dump(&info);
    } else {
        let get = |key: &str| string_value(&info, key).unwrap_or_else(|| "<missing>".to_owned());
        debug!(
            "event: playerInfo state={} artist={} name={}",
            get("Player State"),
            get("Artist"),
            get("Name")
        );
    }
}

fn on_app_terminated(n: &NSNotification) {
    let Some(info) = n.userInfo() else { return };
    let key: &AnyObject = unsafe { NSWorkspaceApplicationKey };
    let bundle_id = info
        .objectForKey(key)
        .and_then(|app| {
            app.downcast_ref::<NSRunningApplication>()
                .and_then(|app| app.bundleIdentifier())
        })
        .map(|id| id.to_string());
    if bundle_id.as_deref() == Some(MUSIC_BUNDLE_ID) {
        info!("event: Music terminated");
    }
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
