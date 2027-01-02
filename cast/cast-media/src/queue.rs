//! The shared playback queue. The Cast media session survives item transitions.
use cast_receiver::messages::{
    media_command as flags, LoadRequest, QueueItem, QueueLoadRequest, QueueRequest, RepeatMode,
};
use serde_json::{json, Value};
use std::collections::HashSet;

const MAX_ITEMS: usize = 1000;

#[derive(Clone)]
pub(super) struct Queue {
    pub items: Vec<QueueItem>,
    pub current: i64,
    pub repeat: RepeatMode,
    pub sequence: i64,
    pub description: cast_receiver::messages::media::QueueDescription,
    original_order: Option<Vec<i64>>,
    next_id: i64,
    pub explicit: bool,
    receiver_ids: bool,
    pub custom_data: Option<Value>,
}

pub(super) enum Edit {
    Insert,
    Update,
    Remove,
    Reorder,
}

pub(super) enum Action {
    Load(Box<LoadRequest>),
    Seek(f64),
    Tracks,
    Stop,
    Status,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            current: 0,
            repeat: RepeatMode::RepeatOff,
            sequence: 0,
            description: Default::default(),
            original_order: None,
            next_id: 1,
            explicit: false,
            receiver_ids: false,
            custom_data: None,
        }
    }
}

impl Queue {
    pub fn from_load(request: QueueLoadRequest, receiver_ids: bool) -> Option<(Self, LoadRequest)> {
        let mut queue = Self {
            explicit: true,
            receiver_ids,
            sequence: 1,
            description: request.description,
            repeat: request.repeat_mode.unwrap_or(RepeatMode::RepeatOff),
            custom_data: request.custom_data,
            ..Self::default()
        };
        let mut items = request.items;
        queue.assign_ids(&mut items)?;
        queue.current = items.get(request.start_index)?.item_id;
        queue.items = items;
        if request.shuffle == Some(true) || queue.repeat == RepeatMode::RepeatAllAndShuffle {
            queue.shuffle();
        }
        let load = queue.load(request.request_id, request.current_time)?;
        Some((queue, load))
    }

    pub fn single(load: &LoadRequest) -> Self {
        Self::single_item(
            QueueItem {
                media: load.media.clone(),
                item_id: 1,
                autoplay: load.autoplay,
                start_time: None,
                preload_time: None,
                playback_duration: None,
                active_track_ids: load.active_track_ids.clone(),
                custom_data: None,
            },
            load.custom_data.clone(),
        )
    }

    pub fn single_item(mut item: QueueItem, custom_data: Option<Value>) -> Self {
        item.item_id = 1;
        Self {
            items: vec![item],
            current: 1,
            next_id: 2,
            custom_data,
            ..Self::default()
        }
    }

    fn assign_ids(&mut self, items: &mut [QueueItem]) -> Option<()> {
        if items.is_empty() || self.items.len() + items.len() > MAX_ITEMS {
            return None;
        }
        let mut assigned: HashSet<_> = self.ids().into_iter().collect();
        for item in items.iter() {
            if !valid(item)
                || (item.item_id != 0
                    && (!self.receiver_ids
                        || !(1..=i32::MAX as i64).contains(&item.item_id)
                        || !assigned.insert(item.item_id)))
            {
                return None;
            }
        }
        for item in items {
            if item.item_id == 0 {
                while assigned.contains(&self.next_id) {
                    self.next_id += 1;
                }
                item.item_id = self.next_id;
                self.next_id += 1;
            }
            if item.media.content_id.trim().is_empty() {
                item.media.content_id = format!("item-{}", item.item_id);
            }
        }
        Some(())
    }

    pub fn ids(&self) -> Vec<i64> {
        self.items.iter().map(|item| item.item_id).collect()
    }
    fn index(&self, id: i64) -> Option<usize> {
        self.items.iter().position(|item| item.item_id == id)
    }
    pub fn active(&self) -> Option<&QueueItem> {
        self.items.get(self.index(self.current)?)
    }
    fn load(&self, request_id: i64, time: Option<f64>) -> Option<LoadRequest> {
        self.item_load(self.active()?, request_id, time)
    }

    pub fn item_load(
        &self,
        item: &QueueItem,
        request_id: i64,
        time: Option<f64>,
    ) -> Option<LoadRequest> {
        let current_time = time.or(item.start_time);
        if current_time.is_some_and(|t| t < 0.0) {
            return None;
        }
        Some(LoadRequest {
            active_track_ids: item.active_track_ids.clone(),
            playback_rate: None,
            request_id,
            media: item.media.clone(),
            autoplay: item.autoplay,
            current_time,
            custom_data: item
                .custom_data
                .clone()
                .or_else(|| self.custom_data.clone()),
        })
    }
    fn wraps(&self) -> bool {
        matches!(
            self.repeat,
            RepeatMode::RepeatAll | RepeatMode::RepeatAllAndShuffle
        )
    }
    pub fn flags(&self) -> i64 {
        let Some(index) = self.index(self.current) else {
            return 0;
        };
        let mut commands = flags::QUEUE_REPEAT_ALL | flags::QUEUE_REPEAT_ONE;
        if self.items.len() > 1 {
            commands |= flags::QUEUE_SHUFFLE;
            if index > 0 || self.wraps() {
                commands |= flags::QUEUE_PREVIOUS;
            }
            if index + 1 < self.items.len() || self.wraps() {
                commands |= flags::QUEUE_NEXT;
            }
        }
        commands
    }
    pub fn shuffled(&self) -> bool {
        self.original_order.is_some()
    }

    fn restore(&mut self) {
        if let Some(order) = self.original_order.take() {
            let positions: std::collections::HashMap<_, _> = order
                .into_iter()
                .enumerate()
                .map(|(i, id)| (id, i))
                .collect();
            self.items.sort_by_key(|item| positions[&item.item_id]);
        }
    }

    fn remember_insertion(&mut self, ids: &[i64], before: Option<i64>) {
        if let Some(order) = &mut self.original_order {
            let index = before
                .and_then(|id| order.iter().position(|v| *v == id))
                .unwrap_or(order.len());
            order.splice(index..index, ids.iter().copied());
        }
    }

    fn shuffle(&mut self) {
        if !self.shuffled() {
            self.original_order = Some(self.ids());
        }
        if let Some(index) = self.index(self.current) {
            self.items.swap(0, index);
            fastrand::shuffle(&mut self.items[1..]);
        }
    }

    pub fn next_item(&self) -> Option<&QueueItem> {
        if self.repeat == RepeatMode::RepeatSingle {
            return self.active();
        }
        let next = self.index(self.current)? + 1;
        if next == self.items.len() && !self.wraps() {
            return None;
        }
        self.items.get(next % self.items.len())
    }

    pub fn advance(&mut self) -> Option<LoadRequest> {
        self.current = self.next_item()?.item_id;
        self.load(0, None)
    }

    /// Commit only the missing edge of a receiver-provided window. Reject stale
    /// anchors and oversized pages without changing the existing list.
    pub fn extend_range(&mut self, r: &QueueRequest) -> Option<Vec<Value>> {
        let anchor = r.item_id?;
        let index = self.index(anchor)?;
        let prev = r.prev_count.unwrap_or_default();
        let next = r.next_count.unwrap_or_default();
        if !self.receiver_ids || (prev == 0 && next == 0) {
            return None;
        }
        let (left, right) = match (prev, next) {
            (0, _) => (&[][..], r.items.as_slice()),
            (_, 0) => (r.items.as_slice(), &[][..]),
            _ => {
                let split = r.items.iter().position(|item| item["itemId"] == anchor)?;
                (&r.items[..split], &r.items[split + 1..])
            }
        };
        let mut staged = self.clone();
        let mut events = Vec::new();
        for (page, missing, before) in [
            (
                left,
                prev.saturating_sub(index),
                Some(self.items.first()?.item_id),
            ),
            (
                right,
                next.saturating_sub(self.items.len() - index - 1),
                None,
            ),
        ] {
            if page.is_empty() {
                continue;
            }
            if page.len() > missing {
                return None;
            }
            let insert =
                serde_json::from_value(json!({"requestId":0,"mediaSessionId":r.media_session_id,
                "items":page,"insertBefore":before}))
                .ok()?;
            events.push(staged.apply(Edit::Insert, insert)?.1?);
        }
        *self = staged;
        Some(events)
    }

    pub fn query(&self, request: &QueueRequest, range: bool) -> Option<Value> {
        let mut response = json!({"requestId":request.request_id,"sequenceNumber":self.sequence});
        if range {
            let index = self.index(request.item_id?)?;
            let (start, end) = match (
                request.prev_count.unwrap_or_default(),
                request.next_count.unwrap_or_default(),
            ) {
                (0, n) if n > 0 => (
                    index + 1,
                    index
                        .saturating_add(n)
                        .saturating_add(1)
                        .min(self.items.len()),
                ),
                (n, 0) if n > 0 => (index.saturating_sub(n), index),
                (prev, next) if prev > 0 && next > 0 => (
                    index.saturating_sub(prev),
                    (index + 1).saturating_add(next).min(self.items.len()),
                ),
                _ => return None,
            };
            response["type"] = json!("QUEUE_ITEM_IDS");
            response["itemIds"] = json!(&self.ids()[start..end]);
        } else {
            if request.item_ids.len() > self.items.len() {
                return None;
            }
            let mut seen = HashSet::new();
            let items = request
                .item_ids
                .iter()
                .map(|id| {
                    seen.insert(id).then_some(())?;
                    self.items.get(self.index(*id)?)
                })
                .collect::<Option<Vec<_>>>()?;
            response["type"] = json!("QUEUE_ITEMS");
            response["items"] = json!(items);
        }
        Some(response)
    }

    // Work on a copy so a bad ID or malformed patch never leaves half an edit.
    pub fn edit(&mut self, edit: Edit, r: QueueRequest) -> Option<(Action, Option<Value>)> {
        let mut next = self.clone();
        let result = next.apply(edit, r)?;
        *self = next;
        Some(result)
    }

    fn apply(&mut self, edit: Edit, r: QueueRequest) -> Option<(Action, Option<Value>)> {
        let old = self.current;
        let mut target = r.current_item_id;
        let mut reload = false;
        let mut ids = r.item_ids;
        let order = if self.receiver_ids
            && matches!(edit, Edit::Update)
            && r.shuffle.is_some()
            && !ids.is_empty()
        {
            let positions: std::collections::HashMap<_, _> =
                ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();
            if positions.len() != self.items.len()
                || positions.len() != ids.len()
                || self
                    .items
                    .iter()
                    .any(|i| !positions.contains_key(&i.item_id))
            {
                return None;
            }
            Some(positions)
        } else {
            None
        };
        let mut reordered = None;
        let mut change = match edit {
            Edit::Insert => {
                if target.is_some() && r.current_item_index.is_some() {
                    return None;
                }
                let mut incoming = r
                    .items
                    .into_iter()
                    .map(serde_json::from_value)
                    .collect::<Result<Vec<QueueItem>, _>>()
                    .ok()?;
                self.assign_ids(&mut incoming)?;
                ids = incoming.iter().map(|item| item.item_id).collect();
                if let Some(i) = r.current_item_index {
                    target = Some(*ids.get(i)?);
                }
                let position = r
                    .insert_before
                    .and_then(|id| self.index(id))
                    .unwrap_or(self.items.len());
                self.remember_insertion(&ids, r.insert_before);
                self.items.splice(position..position, incoming);
                Some("INSERT")
            }
            Edit::Update => {
                ids.clear();
                for patch in r.items {
                    let id = patch["itemId"].as_i64()?;
                    if ids.contains(&id) {
                        return None;
                    }
                    let index = self.index(id)?;
                    let mut merged = json!(self.items[index]);
                    reload |= id == old && patch.get("media").is_some();
                    merged.as_object_mut()?.extend(patch.as_object()?.clone());
                    let item: QueueItem = serde_json::from_value(merged).ok()?;
                    if !valid(&item) {
                        return None;
                    }
                    self.items[index] = item;
                    ids.push(id);
                }
                (!ids.is_empty()).then_some("ITEMS_CHANGE")
            }
            Edit::Remove | Edit::Reorder => {
                let set: HashSet<_> = ids.iter().copied().collect();
                if ids.is_empty() || set.len() != ids.len() || set.len() > self.items.len() {
                    return None;
                }
                let ordered = ids
                    .iter()
                    .map(|id| self.items.get(self.index(*id)?).cloned())
                    .collect::<Option<Vec<_>>>()?;
                let index = self.index(old)?;
                let position = self.items[..index]
                    .iter()
                    .filter(|item| !set.contains(&item.item_id))
                    .count();
                self.items.retain(|item| !set.contains(&item.item_id));
                if let Some(order) = &mut self.original_order {
                    order.retain(|id| !set.contains(id));
                }
                if matches!(edit, Edit::Reorder) {
                    if r.insert_before.is_some_and(|id| set.contains(&id)) {
                        return None;
                    }
                    let position = r
                        .insert_before
                        .and_then(|id| self.index(id))
                        .unwrap_or(self.items.len());
                    self.remember_insertion(&ids, r.insert_before);
                    self.items.splice(position..position, ordered);
                    reordered = Some(ids);
                    ids = self.ids();
                    Some("UPDATE")
                } else {
                    if set.contains(&old) && !self.items.is_empty() && target.is_none() {
                        target = Some(self.items[position.min(self.items.len() - 1)].item_id);
                    }
                    Some("REMOVE")
                }
            }
        };
        if let Some(mode) = r.repeat_mode {
            self.repeat = mode;
        }
        if !self.items.is_empty() {
            if let Some(jump) = r.jump {
                if target.is_some() {
                    return None;
                }
                let index = (self.index(old)? as i64).checked_add(jump)?;
                let len = self.items.len() as i64;
                let next = if self.wraps() {
                    index.rem_euclid(len)
                } else {
                    index
                };
                target = Some(self.items.get(usize::try_from(next).ok()?)?.item_id);
                reload |= jump != 0;
            }
            if let Some(id) = target {
                self.index(id)?;
                self.current = id;
            }
            let shuffle = r.shuffle.or_else(|| {
                (r.repeat_mode == Some(RepeatMode::RepeatAllAndShuffle)).then_some(true)
            });
            if let Some(enabled) = shuffle.filter(|enabled| *enabled || self.shuffled()) {
                if let Some(positions) = order {
                    if enabled && !self.shuffled() {
                        self.original_order = Some(self.ids());
                    }
                    if !enabled {
                        self.original_order = None;
                    }
                    self.items.sort_by_key(|item| positions[&item.item_id]);
                } else if enabled {
                    self.shuffle();
                } else {
                    self.restore();
                }
                if !enabled && self.repeat == RepeatMode::RepeatAllAndShuffle {
                    self.repeat = RepeatMode::RepeatAll;
                }
                ids = self.ids();
                change = Some("UPDATE");
            }
        }
        self.explicit = true;
        let action = if self.items.is_empty() {
            Action::Stop
        } else if reload || self.current != old {
            Action::Load(Box::new(self.load(r.request_id, r.current_time)?))
        } else if let Some(time) = r.current_time {
            if time < 0.0 {
                return None;
            }
            Action::Seek(time)
        } else {
            Action::Status
        };
        let event = change.map(|kind| {
            self.sequence += 1;
            let mut event = json!({
                "type":"QUEUE_CHANGE", "requestId":0, "changeType":kind,
                "itemIds":ids, "sequenceNumber":self.sequence
            });
            if let Some(before) = r.insert_before {
                event["insertBefore"] = json!(before);
            }
            if let Some(moved) = reordered {
                event["reorderItemIds"] = json!(moved);
            }
            event
        });
        Some((action, event))
    }
}

fn valid(item: &QueueItem) -> bool {
    super::controls::valid_tracks(
        &item.media.tracks,
        item.active_track_ids.as_deref().unwrap_or_default(),
    ) && item.start_time.is_none_or(|t| t >= 0.0)
        && item.playback_duration.is_none_or(|s| s > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist() -> Queue {
        let request = serde_json::from_value(json!({
            "requestId":1, "startIndex":1, "currentTime":8.0,
            "items":[{"media":{"contentId":"first"}},{"media":{"contentId":"second"},"startTime":3.0}]
        })).unwrap();
        let (queue, load) = Queue::from_load(request, false).unwrap();
        assert_eq!(load.current_time, Some(8.0));
        queue
    }

    fn request(mut fields: Value) -> QueueRequest {
        fields["requestId"] = json!(7);
        fields["mediaSessionId"] = json!(2);
        serde_json::from_value(fields).unwrap()
    }

    #[test]
    fn receiver_can_mix_stable_and_automatic_ids_without_collisions() {
        let request: QueueLoadRequest = serde_json::from_value(json!({"requestId":1,
            "items":[{"media":{"contentId":"first"}},{"itemId":1,"media":{"contentId":"second"}}]}))
        .unwrap();
        assert!(Queue::from_load(request.clone(), false).is_none());
        let (mut queue, _) = Queue::from_load(request.clone(), true).unwrap();
        assert_eq!(queue.ids(), [2, 1]);
        let mut duplicate = request.items;
        assert!(queue.assign_ids(&mut duplicate).is_none());
    }

    #[test]
    fn invalid_second_edge_and_duplicate_shuffle_order_leave_queue_unchanged() {
        let mut queue = playlist();
        queue.receiver_ids = true;
        let window = request(json!({"itemId":1,"prevCount":1,"nextCount":2,"items":[
            {"itemId":3,"media":{"contentId":"before"}},{"itemId":1},
            {"itemId":3,"media":{"contentId":"conflict"}}
        ]}));
        assert!(queue.extend_range(&window).is_none());
        assert!(queue
            .edit(
                Edit::Update,
                request(json!({"shuffle":true,"itemIds":[2,2]}))
            )
            .is_none());
        assert_eq!(queue.ids(), [1, 2]);
        assert_eq!(queue.sequence, 1);
    }

    #[test]
    fn unshuffle_preserves_edits_and_selected_item() {
        let mut queue = playlist();
        queue
            .edit(Edit::Update, request(json!({"shuffle":true})))
            .unwrap();
        assert_eq!(queue.ids(), [2, 1]);
        queue.edit(Edit::Insert,request(json!({"items":[{"media":{"contentId":"third"}},{"media":{"contentId":"fourth"}}],"insertBefore":2}))).unwrap();
        queue
            .edit(Edit::Remove, request(json!({"itemIds":[3]})))
            .unwrap();
        queue
            .edit(
                Edit::Reorder,
                request(json!({"itemIds":[4],"insertBefore":1})),
            )
            .unwrap();
        queue
            .edit(Edit::Update, request(json!({"shuffle":false})))
            .unwrap();
        assert_eq!(queue.ids(), [4, 1, 2]);
        assert_eq!(queue.current, 2);
        assert!(!queue.shuffled());
    }

    #[test]
    fn repeat_uses_item_start_and_preserves_receiver_ids() {
        let mut queue = playlist();
        assert!(queue.advance().is_none());
        queue
            .edit(Edit::Update, request(json!({"repeatMode":"REPEAT_SINGLE"})))
            .unwrap();
        let repeated = queue.advance().unwrap();
        assert_eq!(repeated.current_time, Some(3.0));
        assert_eq!(repeated.media.content_id, "second");
        queue
            .edit(Edit::Update, request(json!({"repeatMode":"REPEAT_ALL"})))
            .unwrap();
        assert_eq!(queue.advance().unwrap().media.content_id, "first");
        assert_eq!(queue.current, 1);
        let before = queue.ids();
        queue
            .edit(Edit::Update, request(json!({"shuffle":true})))
            .unwrap();
        let mut shuffled = queue.ids();
        shuffled.sort_unstable();
        assert_eq!(shuffled, before);
    }

    #[test]
    fn atomic_insert_selects_new_item_and_failed_patch_is_rolled_back() {
        let mut queue = playlist();
        let (action, _) = queue
            .edit(
                Edit::Insert,
                request(json!({
                    "items":[{"media":{"contentId":"third"},"autoplay":false}],
                    "insertBefore":2,"currentItemIndex":0
                })),
            )
            .unwrap();
        assert!(
            matches!(action,Action::Load(load) if !load.autoplay && load.media.content_id=="third")
        );
        assert_eq!(queue.ids(), [1, 3, 2]);
        let patch =
            request(json!({"items":[{"itemId":3,"autoplay":true},{"itemId":999,"startTime":10}]}));
        assert!(queue.edit(Edit::Update, patch).is_none());
        assert!(!queue.active().unwrap().autoplay);
        assert_eq!(queue.sequence, 2);
        let range = request(json!({"itemId":3,"nextCount":5}));
        assert_eq!(queue.query(&range, true).unwrap()["itemIds"], json!([2]));
    }
}
