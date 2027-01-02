/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UITableView`.
//!
//! This models the historical data-source-driven table contract used by early
//! iPhone applications. Cell reuse and decorations remain intentionally basic.

use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::NSInteger;
use crate::objc::{
    autorelease, id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil,
    objc_classes, release, retain, todo_objc_setter, ClassExports, NSZonePtr, SEL,
};

type UITableViewStyle = NSInteger;
const UITableViewStylePlain: UITableViewStyle = 0;
type UITableViewCellSeparatorStyle = NSInteger;
type UITableViewScrollPosition = NSInteger;
const UITableViewScrollPositionNone: UITableViewScrollPosition = 0;
const UITableViewScrollPositionTop: UITableViewScrollPosition = 1;
const UITableViewScrollPositionMiddle: UITableViewScrollPosition = 2;
const UITableViewScrollPositionBottom: UITableViewScrollPosition = 3;

// locationInView: is already in the table's bounds space. Scrolling
// changes the bounds origin, so adding contentOffset again skips rows.
fn row_for_touch(point: CGPoint, row_height: CGFloat) -> NSInteger {
    if !point.y.is_finite() || !row_height.is_finite() || row_height <= 0.0 {
        return -1;
    }
    (point.y / row_height).floor() as NSInteger
}

fn index_path_for_flat_row(
    section_row_counts: &[NSInteger],
    mut flat_row: NSInteger,
) -> Option<(NSInteger, NSInteger)> {
    if flat_row < 0 {
        return None;
    }
    for (section, row_count) in section_row_counts.iter().copied().enumerate() {
        if flat_row < row_count {
            return Some((section as NSInteger, flat_row));
        }
        flat_row -= row_count;
    }
    None
}

pub struct UITableViewHostObject {
    superclass: super::UIScrollViewHostObject,
    /// UITableViewDataSource, weak reference
    data_source: id,
    background_view: id,
    style: UITableViewStyle,
    row_height: CGFloat,
    section_row_counts: Vec<NSInteger>,
    allows_selection: bool,
    editing_selection: bool,
    editing: bool,
    visible_cells: Vec<id>,
    /// Cells retained by the table after leaving the visible hierarchy.
    reusable_cells: Vec<id>,
    /// Retained immutable NSIndexPath for the current programmatic or user
    /// selection. Selection highlighting is not rendered yet.
    selected_index_path: id,
    /// A data source may select a row reentrantly while reloadData is still
    /// constructing cells, before section_row_counts is committed.
    is_reloading: bool,
    needs_initial_reload: bool,
    pending_selection_scroll: Option<(UITableViewScrollPosition, bool)>,
    diagnostic_reload_logs: u8,
    diagnostic_selection_logs: u8,
}
impl_HostObject_with_superclass!(UITableViewHostObject);
impl Default for UITableViewHostObject {
    fn default() -> Self {
        UITableViewHostObject {
            superclass: Default::default(),
            data_source: nil,
            background_view: nil,
            style: UITableViewStylePlain,
            row_height: 44.0,
            section_row_counts: Vec::new(),
            allows_selection: true,
            editing_selection: false,
            editing: false,
            visible_cells: Vec::new(),
            reusable_cells: Vec::new(),
            selected_index_path: nil,
            is_reloading: false,
            needs_initial_reload: false,
            pending_selection_scroll: None,
            diagnostic_reload_logs: 0,
            diagnostic_selection_logs: 0,
        }
    }
}

// Unlike cells the table background stays fixed to the viewport. In
// content coordinates that means following the bounds origin as it scrolls.
fn align_background(env: &mut crate::Environment, table: id) {
    let background = env.objc.borrow::<UITableViewHostObject>(table).background_view;
    if background != nil {
        let bounds: CGRect = msg![env; table bounds];
        let current: CGRect = msg![env; background frame];
        if current != bounds {
            () = msg![env; background setFrame:bounds];
        }
    }
}

// Keep the selection model and the visible cell in sync. Guest setters can
// synchronously change selection, so resolve the current row after clearing
// the previous row. Never ask the data source to create an offscreen cell.
fn sync_selection(env: &mut crate::Environment, table: id, old: id, animated: bool) {
    let host = env.objc.borrow::<UITableViewHostObject>(table);
    if host.is_reloading || host.visible_cells.is_empty() {
        return;
    }
    if old != nil {
        let cell: id = msg![env; table cellForRowAtIndexPath:old];
        if cell != nil {
            retain(env, cell);
            () = msg![env; cell setSelected:false animated:animated];
            release(env, cell);
        }
    }
    let selected = env.objc.borrow::<UITableViewHostObject>(table).selected_index_path;
    if selected != nil {
        retain(env, selected);
        let cell: id = msg![env; table cellForRowAtIndexPath:selected];
        if cell != nil && env.objc.borrow::<UITableViewHostObject>(table).selected_index_path == selected {
            retain(env, cell);
            () = msg![env; cell setSelected:true animated:animated];
            release(env, cell);
        }
        release(env, selected);
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UITableView: UIScrollView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UITableViewHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (bool)isEditing {
    env.objc.borrow::<UITableViewHostObject>(this).editing
}
- (())setEditing:(bool)editing {
    () = msg![env; this setEditing:editing animated:false];
}
- (())setEditing:(bool)editing animated:(bool)animated {
    // State only. Editing controls and row deletion are not rendered yet.
    let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
    if host.editing == editing { return; }
    host.editing = editing;
    let cells = host.visible_cells.clone();
    for cell in cells {
        if !env.objc.borrow::<UITableViewHostObject>(this).visible_cells.contains(&cell) { continue; }
        if env.objc.borrow::<UITableViewHostObject>(this).editing != editing { break; }
        () = msg![env; cell setEditing:editing animated:animated];
    }
}
- (id)dataSource {
    env.objc.borrow::<UITableViewHostObject>(this).data_source
}
- (())setDataSource:(id)data_source {
    let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
    if host.data_source != data_source {
        host.data_source = data_source;
        // The controller may still be initializing the model.
        host.needs_initial_reload = true;
        () = msg![env; this setNeedsLayout];
    }
}

- (())layoutSubviews {
    () = msg_super![env; this layoutSubviews];
    align_background(env, this);
    let host = env.objc.borrow::<UITableViewHostObject>(this);
    if host.needs_initial_reload && !host.is_reloading {
        () = msg![env; this reloadData];
    }
}

- (id)initWithFrame:(CGRect)frame style:(UITableViewStyle)style {
    let this: id = msg![env; this initWithFrame:frame];
    env.objc.borrow_mut::<UITableViewHostObject>(this).style = style;
    this
}
- (UITableViewStyle)style {
    env.objc.borrow::<UITableViewHostObject>(this).style
}

- (CGFloat)rowHeight {
    env.objc.borrow::<UITableViewHostObject>(this).row_height
}
- (())setRowHeight:(CGFloat)row_height {
    env.objc.borrow_mut::<UITableViewHostObject>(this).row_height = row_height;
}

// Nothing is drawn yet, so these do nothing.
- (())setSeparatorStyle:(UITableViewCellSeparatorStyle)style {
    todo_objc_setter!(this, style);
}
- (())setSeparatorColor:(id)color {
    todo_objc_setter!(this, color);
}
- (())setSectionHeaderHeight:(CGFloat)height {
    todo_objc_setter!(this, height);
}
- (())setSectionFooterHeight:(CGFloat)height {
    todo_objc_setter!(this, height);
}
- (())setAllowsSelectionDuringEditing:(bool)allows {
    env.objc.borrow_mut::<UITableViewHostObject>(this).editing_selection = allows;
}
- (bool)allowsSelectionDuringEditing {
    env.objc.borrow::<UITableViewHostObject>(this).editing_selection
}
- (())setAllowsSelection:(bool)allows {
    env.objc.borrow_mut::<UITableViewHostObject>(this).allows_selection = allows;
}
- (bool)allowsSelection {
    env.objc.borrow::<UITableViewHostObject>(this).allows_selection
}
- (())setTableHeaderView:(id)view {
    todo_objc_setter!(this, view);
}
- (())setTableFooterView:(id)view {
    todo_objc_setter!(this, view);
}
- (id)backgroundView {
    env.objc.borrow::<UITableViewHostObject>(this).background_view
}
- (())setBackgroundView:(id)view {
    let old = env.objc.borrow::<UITableViewHostObject>(this).background_view;
    if old == view {
        return;
    }
    retain(env, view);
    env.objc.borrow_mut::<UITableViewHostObject>(this).background_view = view;
    if old != nil {
        () = msg![env; old removeFromSuperview];
        release(env, old);
    }
    if view != nil {
        () = msg![env; this insertSubview:view atIndex:0i32];
        align_background(env, this);
    }
}
- (())setBounds:(CGRect)bounds {
    () = msg_super![env; this setBounds:bounds];
    align_background(env, this);
}
- (())reloadData {
    env.diagnostic_selector_event("table-reload-begin", this, nil, "reloadData", nil, None);
    {
        let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
        host.is_reloading = true;
        host.needs_initial_reload = false;
        host.pending_selection_scroll = None;
    }
    let old_cells = std::mem::take(
        &mut env.objc.borrow_mut::<UITableViewHostObject>(this).visible_cells,
    );
    for cell in old_cells {
        let reuse_identifier: id = msg![env; cell reuseIdentifier];
        if reuse_identifier != nil {
            // Transfer the subview's ownership into the bounded reuse pool
            // before removeFromSuperview releases the hierarchy's retain.
            retain(env, cell);
        }
        () = msg![env; cell removeFromSuperview];
        if reuse_identifier != nil {
            env.objc
                .borrow_mut::<UITableViewHostObject>(this)
                .reusable_cells
                .push(cell);
        }
    }
    let data_source = env.objc.borrow::<UITableViewHostObject>(this).data_source;
    let mut section_row_counts = Vec::new();
    if data_source != nil {
        let sections_selector = env.objc.register_host_selector(
            "numberOfSectionsInTableView:".to_string(),
            &mut env.mem,
        );
        let provides_sections: bool = msg![env; data_source respondsToSelector:sections_selector];
        let section_count: NSInteger = if provides_sections {
            msg![env; data_source numberOfSectionsInTableView:this]
        } else {
            1
        };
        assert!(
            section_count >= 0,
            "UITableView data source returned a negative section count"
        );
        for section in 0..section_count {
            let row_count: NSInteger =
                msg![env; data_source tableView:this numberOfRowsInSection:section];
            assert!(
                row_count >= 0,
                "UITableView data source returned a negative row count"
            );
            section_row_counts.push(row_count);
        }
    }

    let row_height = env.objc.borrow::<UITableViewHostObject>(this).row_height;
    let total_rows: NSInteger = section_row_counts.iter().copied().sum();
    let bounds: CGRect = msg![env; this bounds];
    let size = CGSize {
        width: bounds.size.width,
        height: total_rows as CGFloat * row_height,
    };
    () = msg![env; this setContentSize:size];

    // Older applications often construct their entire short menu table in one
    // pass. Ask the data source for those cells and install them as ordinary
    // subviews. Bound the eager implementation so a very large data set cannot
    // turn this partial contract into unbounded work; later cell reuse can lift
    // this limit without changing the data-source semantics.
    let mut cells = Vec::new();
    let mut flat_row: NSInteger = 0;
    const MAX_EAGER_CELLS: usize = 512;
    'sections: for (section, row_count) in section_row_counts.iter().copied().enumerate() {
        let section = section as NSInteger;
        for row in 0..row_count {
            if cells.len() == MAX_EAGER_CELLS {
                log!("UITableView {:?}: bounded eager cell limit reached", this);
                break 'sections;
            }
            let index_path: id =
                msg_class![env; NSIndexPath indexPathForRow:row inSection:section];
            let cell: id = msg![env; data_source tableView:this cellForRowAtIndexPath:index_path];
            assert_ne!(cell, nil, "UITableView data source returned a nil cell");
            if env.objc.borrow::<UITableViewHostObject>(this).editing {
                () = msg![env; cell setEditing:true animated:false];
            }
            let frame = CGRect {
                origin: CGPoint { x: 0.0, y: flat_row as CGFloat * row_height },
                size: CGSize { width: bounds.size.width, height: row_height },
            };
            () = msg![env; cell setFrame:frame];
            () = msg![env; this addSubview:cell];
            cells.push(cell);
            flat_row += 1;
        }
    }
    let (visible_count, reusable_count, should_log, pending_scroll, selected_index_path) = {
        let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
        host.section_row_counts = section_row_counts;
        host.visible_cells = cells;
        host.is_reloading = false;
        let pending_scroll = host.pending_selection_scroll.take();
        let selected_index_path = host.selected_index_path;
        let should_log = host.diagnostic_reload_logs < 8;
        if should_log {
            host.diagnostic_reload_logs += 1;
        }
        (
            host.visible_cells.len(),
            host.reusable_cells.len(),
            should_log,
            pending_scroll,
            selected_index_path,
        )
    };
    if let Some((position, animated)) = pending_scroll {
        if selected_index_path != nil {
            () = msg![env; this scrollToRowAtIndexPath:selected_index_path
                                  atScrollPosition:position
                                          animated:animated];
        }
    }
    sync_selection(env, this, nil, false);
    if should_log {
        let counts = env
            .objc
            .borrow::<UITableViewHostObject>(this)
            .section_row_counts
            .clone();
        // CGRect/CGSize use the guest ABI's packed representation. Copy their
        // fields before formatting so the logger never creates unaligned
        // references to packed members.
        let bounds_x = bounds.origin.x;
        let bounds_y = bounds.origin.y;
        let bounds_width = bounds.size.width;
        let bounds_height = bounds.size.height;
        let content_width = size.width;
        let content_height = size.height;
        log!(
            "UITableView bounded reload: table={:?} data-source={:?} sections={:?} total-rows={} row-height={} bounds=({}, {}, {}, {}) content-size=({}, {}) visible-cells={} reusable-cells={}",
            this,
            data_source,
            counts,
            total_rows,
            row_height,
            bounds_x,
            bounds_y,
            bounds_width,
            bounds_height,
            content_width,
            content_height,
            visible_count,
            reusable_count
        );
    }
    env.diagnostic_selector_event(
        "table-reload-end", this, data_source, "reloadData", nil, Some(total_rows as f64)
    );
    log_dbg!(
        "[(UITableView*) {:?} reloadData] laid out {} uniform rows",
        this,
        total_rows
    );
}

- (id)dequeueReusableCellWithIdentifier:(id)identifier {
    assert_ne!(identifier, nil, "UITableView reuse identifier must not be nil");
    let reusable_cells = env
        .objc
        .borrow::<UITableViewHostObject>(this)
        .reusable_cells
        .clone();
    let mut matching_index = None;
    for (index, cell) in reusable_cells.into_iter().enumerate() {
        let candidate: id = msg![env; cell reuseIdentifier];
        let matches: bool = candidate != nil && msg![env; candidate isEqual:identifier];
        if matches {
            matching_index = Some(index);
            break;
        }
    }
    let Some(index) = matching_index else {
        return nil;
    };
    let cell = env
        .objc
        .borrow_mut::<UITableViewHostObject>(this)
        .reusable_cells
        .remove(index);
    () = msg![env; cell prepareForReuse];
    autorelease(env, cell)
}

- (CGRect)rectForRowAtIndexPath:(id)index_path {
    if index_path == nil {
        return CGRect::default();
    }
    let section: NSInteger = msg![env; index_path section];
    let row: NSInteger = msg![env; index_path row];
    let bounds: CGRect = msg![env; this bounds];
    let host = env.objc.borrow::<UITableViewHostObject>(this);
    let Some(&count) = host.section_row_counts.get(section as usize) else {
        return CGRect::default();
    };
    if row < 0 || row >= count {
        return CGRect::default();
    }
    // Match reloadData's fixed height layout in content coordinates, even
    // for rows beyond the eager cell limit. Scrolling changes bounds.origin.
    let preceding: i64 = host.section_row_counts[..section as usize]
        .iter().map(|&n| i64::from(n)).sum();
    CGRect {
        origin: CGPoint { x: 0.0, y: (preceding + i64::from(row)) as CGFloat * host.row_height },
        size: CGSize { width: bounds.size.width, height: host.row_height },
    }
}

- (id)cellForRowAtIndexPath:(id)index_path {
    if index_path == nil {
        return nil;
    }
    let section: NSInteger = msg![env; index_path section];
    let row: NSInteger = msg![env; index_path row];
    if section < 0 || row < 0 {
        return nil;
    }
    let host = env.objc.borrow::<UITableViewHostObject>(this);
    let Some(&row_count) = host.section_row_counts.get(section as usize) else {
        return nil;
    };
    if row >= row_count {
        return nil;
    }
    let preceding_rows: NSInteger = host.section_row_counts[..section as usize]
        .iter()
        .copied()
        .sum();
    // This partial table implementation eagerly materializes up to a bounded
    // number of cells. Native UITableView returns nil when a valid row is not
    // currently visible/materialized.
    host.visible_cells
        .get((preceding_rows + row) as usize)
        .copied()
        .unwrap_or(nil)
}

- (NSInteger)numberOfSections {
    env.objc.borrow::<UITableViewHostObject>(this).section_row_counts.len() as NSInteger
}

- (NSInteger)numberOfRowsInSection:(NSInteger)section {
    if section < 0 {
        return 0;
    }
    env.objc
        .borrow::<UITableViewHostObject>(this)
        .section_row_counts
        .get(section as usize)
        .copied()
        .unwrap_or(0)
}

- (())dealloc {
    let background = std::mem::replace(
        &mut env.objc.borrow_mut::<UITableViewHostObject>(this).background_view, nil,
    );
    release(env, background);
    let (reusable_cells, selected_index_path) = {
        let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
        (
            std::mem::take(&mut host.reusable_cells),
            std::mem::replace(&mut host.selected_index_path, nil),
        )
    };
    for cell in reusable_cells {
        release(env, cell);
    }
    release(env, selected_index_path);
    msg_super![env; this dealloc]
}

- (())scrollToRowAtIndexPath:(id)index_path
            atScrollPosition:(UITableViewScrollPosition)position
                    animated:(bool)_animated {
    assert_ne!(index_path, nil, "UITableView cannot scroll to a nil index path");
    // A controller may request its initial position before the first layout.
    let host = env.objc.borrow::<UITableViewHostObject>(this);
    if host.needs_initial_reload && !host.is_reloading {
        retain(env, index_path);
        () = msg![env; this reloadData];
        autorelease(env, index_path);
    }
    let section: NSInteger = msg![env; index_path section];
    let row: NSInteger = msg![env; index_path row];
    let (row_height, content_height, row_start, current_offset) = {
        let host = env.objc.borrow::<UITableViewHostObject>(this);
        assert!(
            section >= 0 && (section as usize) < host.section_row_counts.len(),
            "UITableView section is out of range"
        );
        let row_count = host.section_row_counts[section as usize];
        assert!(
            row >= 0 && row < row_count,
            "UITableView row is out of range"
        );
        let preceding_rows: NSInteger = host.section_row_counts[..section as usize]
            .iter()
            .copied()
            .sum();
        let row_height = host.row_height;
        let content_height = host
            .section_row_counts
            .iter()
            .copied()
            .sum::<NSInteger>() as CGFloat
            * row_height;
        let row_start = (preceding_rows + row) as CGFloat * row_height;
        (
            row_height,
            content_height,
            row_start,
            host.superclass.content_offset,
        )
    };

    let bounds: CGRect = msg![env; this bounds];
    let target = match position {
        UITableViewScrollPositionNone => {
            if row_start < current_offset.y {
                row_start
            } else if row_start + row_height > current_offset.y + bounds.size.height {
                row_start + row_height - bounds.size.height
            } else {
                current_offset.y
            }
        }
        UITableViewScrollPositionTop => row_start,
        UITableViewScrollPositionMiddle => row_start - (bounds.size.height - row_height) / 2.0,
        UITableViewScrollPositionBottom => row_start - (bounds.size.height - row_height),
        _ => panic!("Unknown UITableViewScrollPosition {position}"),
    };
    let max_offset = (content_height - bounds.size.height).max(0.0);
    let target = target.max(0.0).min(max_offset);
    if target != current_offset.y {
        let offset = CGPoint {
            x: current_offset.x,
            y: target,
        };
        () = msg![env; this setContentOffset:offset];
    }
}
- (())selectRowAtIndexPath:(id)index_path
                  animated:(bool)animated
            scrollPosition:(UITableViewScrollPosition)position {
    let stored: id = if index_path == nil {
        nil
    } else {
        msg![env; index_path copy]
    };
    let (old, is_reloading) = {
        let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
        let old = std::mem::replace(&mut host.selected_index_path, stored);
        if index_path == nil {
            host.pending_selection_scroll = None;
        } else if host.is_reloading {
            host.pending_selection_scroll = Some((position, animated));
        }
        (old, host.is_reloading)
    };
    if index_path != nil && !is_reloading {
        () = msg![env; this scrollToRowAtIndexPath:index_path
                              atScrollPosition:position
                                      animated:animated];
    }
    sync_selection(env, this, old, animated);
    release(env, old);
}
- (id)indexPathsForVisibleRows {
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
            log!("coverage26 rows");
        }
    }
    // reloadData mounts a bounded set of equal-height cells across sections.
    // Bounds already include the content offset. Count partially visible rows
    // and exclude exact edge contacts. Do not trigger data-source callbacks.
    let bounds: CGRect = msg![env; this bounds];
    let host = env.objc.borrow::<UITableViewHostObject>(this);
    let h = host.row_height;
    if !(bounds.size.height > 0.0 && bounds.size.width > 0.0 && h > 0.0)
        || bounds.origin.x >= bounds.size.width || bounds.origin.x + bounds.size.width <= 0.0 {
        return nil;
    }
    let paths: Vec<_> = (0..host.visible_cells.len())
        .filter(|&i| {
            let start = i as CGFloat * h;
            start + h > bounds.origin.y && start < bounds.origin.y + bounds.size.height
        })
        .filter_map(|i| index_path_for_flat_row(&host.section_row_counts, i as NSInteger))
        .collect();
    if paths.is_empty() {
        return nil;
    }
    let mut owned = Vec::with_capacity(paths.len());
    for (section, row) in paths {
        let path: id = msg_class![env; NSIndexPath indexPathForRow:row inSection:section];
        retain(env, path);
        owned.push(path);
    }
    let array = crate::frameworks::foundation::ns_array::from_vec(env, owned);
    autorelease(env, array)
}

- (id)indexPathForSelectedRow {
    env.objc.borrow::<UITableViewHostObject>(this).selected_index_path
}
- (())deselectRowAtIndexPath:(id)index_path animated:(bool)animated {
    let selected = env
        .objc
        .borrow::<UITableViewHostObject>(this)
        .selected_index_path;
    let should_clear: bool = selected != nil
        && index_path != nil
        && msg![env; selected isEqual:index_path];
    if should_clear {
        let old = {
            let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
            host.pending_selection_scroll = None;
            std::mem::replace(&mut host.selected_index_path, nil)
        };
        sync_selection(env, this, old, animated);
        release(env, old);
    }
}

- (())touchesEnded:(id)touches withEvent:(id)_event {
    let (allows_selection, was_dragging, offset, counts, row_height) = {
        let host = env.objc.borrow::<UITableViewHostObject>(this);
        (
            if host.editing { host.editing_selection } else { host.allows_selection },
            host.superclass.dragging,
            host.superclass.content_offset,
            host.section_row_counts.clone(),
            host.row_height,
        )
    };
    env.objc.borrow_mut::<UITableViewHostObject>(this).superclass.dragging = false;
    if !allows_selection || was_dragging || counts.is_empty() {
        return;
    }
    let touch: id = msg![env; touches anyObject];
    let point: CGPoint = msg![env; touch locationInView:this];
    let flat = row_for_touch(point, row_height);
    let selected = index_path_for_flat_row(&counts, flat);
    let should_log = {
        let host = env.objc.borrow_mut::<UITableViewHostObject>(this);
        let should_log = host.diagnostic_selection_logs < 24;
        if should_log {
            host.diagnostic_selection_logs += 1;
        }
        should_log
    };
    if should_log {
        // CGPoint is packed for the guest ABI; copy before formatting.
        let point_x = point.x;
        let point_y = point.y;
        let offset_x = offset.x;
        let offset_y = offset.y;
        log!(
            "UITableView bounded selection: table={:?} touch={:?} point=({}, {}) content-offset=({}, {}) row-height={} flat-row={} sections={:?} selected={:?}",
            this,
            touch,
            point_x,
            point_y,
            offset_x,
            offset_y,
            row_height,
            flat,
            counts,
            selected
        );
    }
    let Some((section, row)) = selected else {
        env.diagnostic_selector_event("table-selection-miss", this, nil, "touchesEnded:", touch, None);
        return;
    };
    let index_path: id = msg_class![env; NSIndexPath indexPathForRow:row inSection:section];
    let selected: id = msg![env; index_path copy];
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UITableViewHostObject>(this).selected_index_path,
        selected,
    );
    sync_selection(env, this, old, false);
    release(env, old);
    let delegate: id = msg![env; this delegate];
    if delegate != nil {
        let selector: SEL = env.objc.register_host_selector(
            "tableView:didSelectRowAtIndexPath:".to_string(), &mut env.mem,
        );
        let responds: bool = msg![env; delegate respondsToSelector:selector];
        if responds {
            env.diagnostic_selector_event(
                "table-selection", this, delegate,
                "tableView:didSelectRowAtIndexPath:", index_path, None
            );
            () = msg![env; delegate tableView:this didSelectRowAtIndexPath:index_path];
        }
    }
}

@end

};

#[cfg(test)]
pub(crate) const TABLE_SOURCE: ClassExports = objc_classes! {
    (env, this, _cmd);
    @implementation PhaseEightSource: NSObject
    - (NSInteger)tableView:(id)_table numberOfRowsInSection:(NSInteger)_section {
        2
    }
    - (id)tableView:(id)_table cellForRowAtIndexPath:(id)_path {
        let cell: id = msg_class![env; UITableViewCell alloc];
        let cell: id = msg![env; cell initWithStyle:0i32 reuseIdentifier:nil];
        autorelease(env, cell)
    }
    @end
};

#[cfg(test)]
mod tests {
    #[test]
    fn phase28_table_background_tracks_scroll_and_detaches() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let table: id = msg_class![env; UITableView new];
        let bg: id = msg_class![env; UIImageView new];
        let row: id = msg_class![env; UIView new];
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 44.0 },
            size: CGSize { width: 320.0, height: 416.0 },
        };
        () = msg![env; table setFrame:frame];
        () = msg![env; table addSubview:row];
        () = msg![env; table setBackgroundView:bg];
        () = msg![env; table setBackgroundView:bg];
        let children: id = msg![env; table subviews];
        let first: id = msg![env; children objectAtIndex:0u32];
        assert_eq!(first, bg);
        for y in [0.0, 145.0, 0.0] {
            let origin = CGPoint { x: 0.0, y };
            () = msg![env; table setContentOffset:origin];
            let got: CGRect = msg![env; bg frame];
            assert_eq!(got, CGRect { origin, size: frame.size });
        }
        () = msg![env; table setBackgroundView:nil];
        let parent: id = msg![env; bg superview];
        assert_eq!(parent, nil);
        () = msg![env; table setBackgroundView:bg];
        release(env, table);
        () = msg![env; pool drain];
        assert_eq!(env.objc.get_refcount(bg).get(), 1);
        release(env, row);
        release(env, bg);
        env.mem.free(stack);
    }

    #[test]
    fn phase28_scrolled_table_tap_uses_content_space_once() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let parent: id = msg_class![env; UIView new];
        let table: id = msg_class![env; UITableView new];
        let frame = CGRect {
            origin: CGPoint { x: 30.0, y: 58.0 },
            size: CGSize { width: 420.0, height: 203.0 },
        };
        () = msg![env; table setFrame:frame];
        () = msg![env; parent addSubview:table];
        for (offset, finger_y, expected) in [(0.0,106.0,0),(113.0,176.0,2),(113.0,211.0,3)] {
            let origin = CGPoint { x: 0.0, y: offset };
            () = msg![env; table setContentOffset:origin];
            let tap = CGPoint { x: 200.0, y: finger_y };
            let point: CGPoint = msg![env; table convertPoint:tap fromView:parent];
            let row = row_for_touch(point, 79.0);
            assert_eq!(index_path_for_flat_row(&[4], row), Some((0, expected)));
        }
        release(env, table);
        release(env, parent);
        () = msg![env; pool drain];
        env.mem.free(stack);
    }

    #[test]
    fn phase26_visible_rows_include_partial_cells_and_exclude_exact_edges() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let table: id = msg_class![env; UITableView new];
        let source: id = msg_class![env; PhaseEightSource new];
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 120.0, height: 44.0 },
        };
        () = msg![env; table setFrame:frame];
        let empty: id = msg![env; table indexPathsForVisibleRows];
        assert_eq!(empty, nil);
        () = msg![env; table setDataSource:source];
        () = msg![env; table reloadData];
        for (y, expected) in [(0.0,1u32), (22.0,2), (44.0,1), (88.0,0)] {
            let point = CGPoint { x: 0.0, y };
            () = msg![env; table setContentOffset:point];
            let rows: id = msg![env; table indexPathsForVisibleRows];
            if expected == 0 {
                assert_eq!(rows, nil);
            } else {
                let count: u32 = msg![env; rows count];
                assert_eq!(count, expected);
                let first: id = msg![env; rows objectAtIndex:0u32];
                let row: NSInteger = msg![env; first row];
                let section: NSInteger = msg![env; first section];
                let state = env.objc.borrow::<UITableViewHostObject>(table);
                assert_eq!(Some((section,row)), index_path_for_flat_row(&state.section_row_counts, (y/44.0) as NSInteger));
            }
        }
        release(env, table);
        release(env, source);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase8_initial_table_layout_is_deferred_and_not_repeated() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let table: id = msg_class![env; UITableView new];
        let source: id = msg_class![env; PhaseEightSource new];
        let cells = |env: &Environment| env.objc.borrow::<UITableViewHostObject>(table).visible_cells.clone();
        () = msg![env; table layoutIfNeeded];
        () = msg![env; table setDataSource:source];
        assert!(cells(env).is_empty());
        () = msg![env; table layoutIfNeeded];
        let first = cells(env);
        assert_eq!(first.len(), 2);
        () = msg![env; table setNeedsLayout];
        () = msg![env; table layoutIfNeeded];
        assert_eq!(cells(env), first);
        () = msg![env; table setDataSource:nil];
        () = msg![env; table layoutIfNeeded];
        assert!(cells(env).is_empty());
        () = msg![env; table setDataSource:source];
        () = msg![env; table reloadData];
        let explicit = cells(env);
        assert_eq!(explicit.len(), 2);
        () = msg![env; table layoutIfNeeded];
        assert_eq!(cells(env), explicit);
        release(env, table);
        release(env, source);
        release(env, pool);
    }

    use super::*;
    use crate::frameworks::foundation::ns_string;
    use crate::Environment;

    #[test]
    fn maps_flat_rows_across_sections_and_rejects_out_of_range_rows() {
        let rows = [2, 0, 3];
        assert_eq!(index_path_for_flat_row(&rows, -1), None);
        assert_eq!(index_path_for_flat_row(&rows, 0), Some((0, 0)));
        assert_eq!(index_path_for_flat_row(&rows, 1), Some((0, 1)));
        assert_eq!(index_path_for_flat_row(&rows, 2), Some((2, 0)));
        assert_eq!(index_path_for_flat_row(&rows, 4), Some((2, 2)));
        assert_eq!(index_path_for_flat_row(&rows, 5), None);
    }

    #[test]
    fn phase28_table_selection_moves_across_sections_and_clears() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let table: id = msg_class![env; UITableView new];
        let a: id = msg_class![env; UITableViewCell new];
        let b: id = msg_class![env; UITableViewCell new];
        let host = env.objc.borrow_mut::<UITableViewHostObject>(table);
        host.section_row_counts = vec![1, 0, 1];
        host.visible_cells = vec![a, b];
        let first: id = msg_class![env; NSIndexPath indexPathForRow:0i32 inSection:0i32];
        let next: id = msg_class![env; NSIndexPath indexPathForRow:0i32 inSection:2i32];
        () = msg![env; table selectRowAtIndexPath:first animated:false scrollPosition:0i32];
        let selected: bool = msg![env; a isSelected];
        assert!(selected);
        () = msg![env; table selectRowAtIndexPath:next animated:false scrollPosition:0i32];
        () = msg![env; table deselectRowAtIndexPath:first animated:false];
        let left: bool = msg![env; a isSelected];
        let right: bool = msg![env; b isSelected];
        assert!(!left && right);
        () = msg![env; table deselectRowAtIndexPath:next animated:false];
        let right: bool = msg![env; b isSelected];
        assert!(!right);
        env.objc.borrow_mut::<UITableViewHostObject>(table).visible_cells.clear();
        for item in [a, b, table, pool] {
            release(env, item);
        }
    }

    #[test]
    fn phase28_table_editing_starts_off_and_tracks_both_setters() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let table: id = msg_class![env; UITableView new];
        let cell: id = msg_class![env; UITableViewCell new];
        env.objc.borrow_mut::<UITableViewHostObject>(table).visible_cells.push(cell);
        let during: bool = msg![env; table allowsSelectionDuringEditing];
        assert!(!during);
        () = msg![env; table setAllowsSelectionDuringEditing:true];
        let during: bool = msg![env; table allowsSelectionDuringEditing];
        assert!(during);
        let initial: bool = msg![env; table isEditing];
        assert!(!initial);
        () = msg![env; table setEditing:true];
        let on: bool = msg![env; table isEditing];
        let cell_on: bool = msg![env; cell isEditing];
        assert!(on && cell_on);
        () = msg![env; table setEditing:false animated:true];
        let off: bool = msg![env; table isEditing];
        let cell_off: bool = msg![env; cell isEditing];
        assert!(!off && !cell_off);
        env.objc.borrow_mut::<UITableViewHostObject>(table).visible_cells.clear();
        release(env, cell);
        release(env, table);
    }

    #[test]
    fn phase28_row_count_query_uses_cached_model_and_rejects_invalid_sections() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack_size = 0x1000;
        let stack = env.mem.alloc(stack_size);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + stack_size;
        let table: id = msg_class![env; UITableView new];
        env.objc
            .borrow_mut::<UITableViewHostObject>(table)
            .section_row_counts = vec![3, 0, 7];
        let sections: NSInteger = msg![env; table numberOfSections];
        assert_eq!(sections, 3);
        let first: NSInteger = msg![env; table numberOfRowsInSection:0i32];
        let empty: NSInteger = msg![env; table numberOfRowsInSection:1i32];
        let last: NSInteger = msg![env; table numberOfRowsInSection:2i32];
        let negative: NSInteger = msg![env; table numberOfRowsInSection:(-1i32)];
        let past_end: NSInteger = msg![env; table numberOfRowsInSection:3i32];
        assert_eq!(first, 3);
        assert_eq!(empty, 0);
        assert_eq!(last, 7);
        assert_eq!(negative, 0);
        assert_eq!(past_end, 0);
        release(env, table);
    }

    #[test]
    fn looks_up_materialized_cell_by_section_and_row() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack_size = 0x1000;
        let stack = env.mem.alloc(stack_size);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + stack_size;
        let table: id = msg_class![env; UITableView new];
        let first: id = msg_class![env; UITableViewCell new];
        let second: id = msg_class![env; UITableViewCell new];
        retain(env, first);
        retain(env, second);
        {
            let host = env.objc.borrow_mut::<UITableViewHostObject>(table);
            host.section_row_counts = vec![1, 1];
            host.visible_cells = vec![first, second];
        }
        let index_path: id = msg_class![env; NSIndexPath indexPathForRow:0i32 inSection:1i32];
        let found: id = msg![env; table cellForRowAtIndexPath:index_path];
        assert_eq!(found, second);
        let mut bounds = CGRect::default();
        bounds.size = CGSize { width: 240.0, height: 60.0 };
        () = msg![env; table setBounds:bounds];
        () = msg![env; table setRowHeight:32.0f32];
        env.objc.borrow_mut::<UITableViewHostObject>(table).section_row_counts = vec![1, 600];
        let distant: id = msg_class![env; NSIndexPath indexPathForRow:550i32 inSection:1i32];
        let frame: CGRect = msg![env; table rectForRowAtIndexPath:distant];
        assert_eq!(frame, CGRect {
            origin: CGPoint { x: 0., y: 551. * 32. },
            size: CGSize { width: 240., height: 32. },
        });
        let invalid: id = msg_class![env; NSIndexPath indexPathForRow:1i32 inSection:0i32];
        let empty: CGRect = msg![env; table rectForRowAtIndexPath:invalid];
        assert_eq!(empty, CGRect::default());
        release(env, table);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn dequeue_matches_identifier_and_transfers_queue_ownership() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        // UIView initialization passes CGRect values through the guest ABI.
        // The lightweight fixture has no stack unless the test supplies one.
        let stack_size = 0x1000;
        let stack = env.mem.alloc(stack_size);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + stack_size;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let table: id = msg_class![env; UITableView new];
        let reuse = ns_string::get_static_str(env, "Cell");
        let other = ns_string::get_static_str(env, "Other");
        let cell: id = msg_class![env; UITableViewCell alloc];
        let cell: id = msg![env; cell initWithStyle:0i32 reuseIdentifier:reuse];
        retain(env, cell);
        env.objc
            .borrow_mut::<UITableViewHostObject>(table)
            .reusable_cells
            .push(cell);
        release(env, cell);
        let missing: id = msg![env; table dequeueReusableCellWithIdentifier:other];
        assert_eq!(missing, nil);
        let returned: id = msg![env; table dequeueReusableCellWithIdentifier:reuse];
        assert_eq!(returned, cell);
        assert!(env
            .objc
            .borrow::<UITableViewHostObject>(table)
            .reusable_cells
            .is_empty());
        release(env, table);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn dev_243_programmatic_selection_is_retained_queryable_and_deferred_during_reload() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack_size = 0x1000;
        let stack = env.mem.alloc(stack_size);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + stack_size;
        let table: id = msg_class![env; UITableView new];
        let path: id = msg_class![env; NSIndexPath indexPathForRow:0i32 inSection:0i32];
        env.objc.borrow_mut::<UITableViewHostObject>(table).is_reloading = true;

        () = msg![env; table selectRowAtIndexPath:path
                                  animated:true
                            scrollPosition:UITableViewScrollPositionTop];

        let selected: id = msg![env; table indexPathForSelectedRow];
        let equal: bool = msg![env; selected isEqual:path];
        assert!(equal);
        assert_eq!(env.objc.get_refcount(path).get(), 2);
        assert_eq!(
            env.objc
                .borrow::<UITableViewHostObject>(table)
                .pending_selection_scroll,
            Some((UITableViewScrollPositionTop, true))
        );

        () = msg![env; table deselectRowAtIndexPath:path animated:false];
        let selected: id = msg![env; table indexPathForSelectedRow];
        assert_eq!(selected, nil);
        assert_eq!(env.objc.get_refcount(path).get(), 1);
        assert!(env
            .objc
            .borrow::<UITableViewHostObject>(table)
            .pending_selection_scroll
            .is_none());

        release(env, table);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
