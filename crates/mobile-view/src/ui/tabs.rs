use super::*;
use reader_core::tabs::{GROUP_COLORS_DARK, GROUP_COLORS_LIGHT, TabGroup};

pub(super) fn group_color(index: u8, dark: bool) -> Color {
    let rgb = if dark { GROUP_COLORS_DARK[index as usize % 8] } else { GROUP_COLORS_LIGHT[index as usize % 8] };
    let channel = |shift: u32| rune::color::srgb_decode(((rgb >> shift) & 0xff) as f32 / 255.0);
    Color { r: channel(16), g: channel(8), b: channel(0), a: 1.0 }
}

pub(super) fn group_color_name(index: u8) -> &'static str {
    match index % 8 {
        0 => t::group_teal(),
        1 => t::group_blue(),
        2 => t::group_purple(),
        3 => t::group_pink(),
        4 => t::group_red(),
        5 => t::group_orange(),
        6 => t::group_yellow(),
        _ => t::group_green(),
    }
}

impl<H: Host> Ui<'_, H> {
    fn tab_button(&self, index: usize, horizontal: bool, compact: bool) -> El {
        let s = self.s;
        let k = self.k;
        let id = s.pages[index].id;
        let title = s.tab_title(index).to_owned();
        let label = if title.is_empty() { t::tabs().to_owned() } else { title.clone() };
        let active = index == s.active_tab;
        let edited = s.tab_dirty(index);
        let ink = if active { k.c.icon_accent } else { k.c.icon_base };
        let fg = if active { k.c.text_base } else { k.c.text_muted };
        let tint = s.pages[index].group.and_then(|gid| s.group_at(gid)).map(|g| group_color(g.color, s.dark).alpha(0.10));
        let mut button = self.button(&label, move |s| s.select_tab_id(id));
        let content = if compact {
            button = button.size(48., 48.).center();
            icon(&ic::FILE_DOCUMENT, 20.).color(ink)
        } else if horizontal {
            button = button.w(176.).h(48.).px(8.);
            row().w_full().center_y().gap(8.).child(icon(&ic::FILE_DOCUMENT, 18.).color(ink)).child(text(title).font(k.ty.ui).color(fg).truncate_middle().min_w(0.).grow(1.)).children(edited.then(|| el().size(6., 6.).radius(3.).fill(k.c.bg_accent)))
        } else {
            button = button.w_full().h(48.).px(8.);
            row().w_full().center_y().gap(8.).child(icon(&ic::FILE_DOCUMENT, 18.).color(ink)).child(text(title).font(if active { k.ty.ui_medium } else { k.ty.ui }).color(fg).truncate_middle().min_w(0.).grow(1.)).children(edited.then(|| el().size(6., 6.).radius(3.).fill(k.c.bg_accent)))
        };
        if active {
            button = button.radius(10.).fill(tint.unwrap_or_else(|| k.c.bg_accent.alpha(0.14)));
        } else if let Some(tint) = tint {
            button = button.radius(10.).fill(tint);
        }
        button.key(format!("tab-{id}")).child(content).on_long_press(move |host: &mut H, _: rune::PointerEvent, _: &mut Tx| host.mobile().open_tab_menu(id)).on_secondary_press(move |host: &mut H, _: rune::PointerPress, _: &mut Tx| host.mobile().open_tab_menu(id))
    }

    fn group_header(&self, group: &TabGroup, horizontal: bool, compact: bool) -> El {
        let s = self.s;
        let k = self.k;
        let id = group.id;
        let name = MobileView::group_label(group);
        let collapsed = group.collapsed;
        let ink = group_color(group.color, s.dark);
        let toggle = self.button(&name, move |s| s.toggle_tab_group(id)).key(format!("group-{id}")).on_long_press(move |host: &mut H, _: rune::PointerEvent, _: &mut Tx| host.mobile().open_group_menu(id)).on_secondary_press(move |host: &mut H, _: rune::PointerPress, _: &mut Tx| host.mobile().open_group_menu(id));
        if compact {
            return el().w_full().h(48.).center().child(toggle.size(48., 48.).center().child(el().size(20., 20.).radius(6.).fill(ink)));
        }
        let toggle = if horizontal { toggle.w(148.).h(48.).px(8.) } else { toggle.grow(1.).min_w(0.).h(48.).px(4.) };
        let chevron = if !collapsed { &ic::CHEVRON_DOWN } else if s.rtl() { &ic::CHEVRON_LEFT } else { &ic::CHEVRON_RIGHT };
        let header = if horizontal { row().w(252.) } else { row().w_full() }.h(48.).center_y().gap(2.).px(if horizontal { 2. } else { 4. }).child(toggle.child(row().w_full().center_y().gap(6.).child(icon(chevron, 14.).color(k.c.icon_muted)).child(el().size(10., 10.).radius(3.).fill(ink)).child(text(name.clone()).font(k.ty.ui_medium).color(k.c.text_base).truncate().min_w(0.).grow(1.)))).child(self.button(t::mobile_more(), move |s| s.open_group_menu(id)).key(format!("group-menu-{id}")).size(48., 48.).center().child(icon(&ic::OUTLINE_DOTS, 18.).color(k.c.icon_muted)));
        if horizontal {
            let open = self.button(t::open_in_group(), move |s| s.request_open_in_group(id)).key(format!("group-open-{id}")).size(48., 48.).center().child(icon(&ic::PLUS, 18.).color(k.c.icon_base));
            header.child(open)
        } else {
            header.child(self.button(t::open_in_group(), move |s| s.request_open_in_group(id)).key(format!("group-open-{id}")).size(48., 48.).center().child(icon(&ic::PLUS, 18.).color(k.c.icon_base))).fill(k.c.layer_01.alpha(0.6)).radius(10.)
        }
    }

    fn resize_handle(&self, x: f32, top: f32, height: f32) -> El {
        let label = t::resize_tab_rail();
        el().key("tab-rail-resize")
            .absolute(x, top)
            .unmirrored()
            .size(48., height)
            .role("separator")
            .label(label.to_owned())
            .touch_drags_at_once()
            .touch_drag_axis(true)
            .drag_threshold(0.)
            .on_drag(|host: &mut H, d: &mut rune::Drag, _: &mut Tx| {
                if d.cancelled {
                    return;
                }
                let s = host.mobile();
                if d.phase == rune::Phase::Down {
                    d.data = s.tab_layout.width;
                }
                let delta = if s.rtl() { -d.dx } else { d.dx };
                s.set_tab_rail_width(d.data + delta);
            })
            .child(el().absolute(23.5, 0.).size(1., height).fill(self.k.c.border_base))
    }

    pub(super) fn tab_rail(&self) -> El {
        let s = self.s;
        let k = self.k;
        let [top, _, bottom, left] = s.insets;
        let rtl = s.rtl();
        let total = s.rail_total();
        let width = s.rail_width();
        let lead = if rtl { 0. } else { left };
        let x = if rtl { s.window[0] - total } else { 0. };
        let pinned = s.tab_layout.pinned;
        let mut inner = col().absolute(lead, top).unmirrored().size(width, (s.window[1] - top - bottom).max(1.));
        let toggle_label = if s.tab_layout.vertical { t::switch_horizontal_tabs() } else { t::switch_vertical_tabs() };
        let toggle_glyph = if s.tab_layout.vertical { &ic::LAYOUT_BOTTOM } else { &ic::LAYOUT_LEFT };
        let pin_label = if pinned { t::collapse_tab_rail() } else { t::expand_tab_rail() };
        let pin_glyph = if pinned { &ic::COLLAPSE } else { &ic::EXPAND };
        let header = if pinned { row().w_full().h(48.).center_y().px(4.).gap(2.).child(text(t::tabs().to_owned()).font(k.ty.ui_medium).color(k.c.text_base).grow(1.).min_w(0.).truncate()).child(self.glyph(toggle_label, toggle_glyph, |s| s.toggle_vertical_tabs())).child(self.glyph(pin_label, pin_glyph, |s| s.toggle_tab_rail())) } else { col().w_full().h(96.).center().child(self.glyph(toggle_label, toggle_glyph, |s| s.toggle_vertical_tabs())).child(self.glyph(pin_label, pin_glyph, |s| s.toggle_tab_rail())) };
        inner = inner.child(header);
        let mut list = col().w_full().grow(1.).min_h(0.).scroll(ScrollSpec::default()).gap(2.).px(4.);
        let mut index = 0;
        while index < s.pages.len() {
            if let Some(gid) = s.pages[index].group
                && let Some(group) = s.group_at(gid)
            {
                let mut end = index + 1;
                while end < s.pages.len() && s.pages[end].group == Some(gid) {
                    end += 1;
                }
                list = list.child(self.group_header(group, false, !pinned));
                if !group.collapsed {
                    for i in index..end {
                        list = list.child(self.tab_button(i, false, !pinned));
                    }
                }
                index = end;
                continue;
            }
            list = list.child(self.tab_button(index, false, !pinned));
            index += 1;
        }
        let plus = if pinned {
            let label = t::open_a_pdf();
            self.button(label, |s| s.request_open_tab()).w_full().h(48.).child(row().w_full().center_y().px(8.).gap(8.).child(icon(&ic::PLUS, 20.).color(k.c.icon_base)).child(text(label.to_owned()).font(k.ty.ui).color(k.c.text_base).truncate().min_w(0.).grow(1.)))
        } else {
            self.glyph(t::open_a_pdf(), &ic::PLUS, |s| s.request_open_tab())
        };
        inner = inner.child(list).child(plus);
        let mut rail = el().key("tab-rail").absolute(x, 0.).unmirrored().size(total, s.window[1]).fill(k.c.bg_base).role("navigation").label(t::tabs()).child(inner);
        if pinned {
            let handle_x = if rtl { -24. } else { lead + width - 24. };
            rail = rail.child(self.resize_handle(handle_x, top, (s.window[1] - top - bottom).max(1.)));
        }
        rail
    }

    pub(super) fn horizontal_tabs_bar(&self) -> El {
        let s = self.s;
        let k = self.k;
        let [top, right, _, left] = s.view_insets();
        let (start, end) = if s.rtl() { (right, left) } else { (left, right) };
        let [w, h] = s.viewport;
        let mut scroll = row().key("tab-strip-items").h(48.).grow(1.).min_w(0.).scroll_x().center_y().pl(start + 4.).gap(4.);
        let mut index = 0;
        while index < s.pages.len() {
            if let Some(gid) = s.pages[index].group
                && let Some(group) = s.group_at(gid)
            {
                let mut end = index + 1;
                while end < s.pages.len() && s.pages[end].group == Some(gid) {
                    end += 1;
                }
                scroll = scroll.child(self.group_header(group, true, false));
                if !group.collapsed {
                    for i in index..end {
                        scroll = scroll.child(self.tab_button(i, true, false));
                    }
                }
                index = end;
                continue;
            }
            scroll = scroll.child(self.tab_button(index, true, false));
            index += 1;
        }
        let toggle_label = if s.tab_layout.vertical { t::switch_horizontal_tabs() } else { t::switch_vertical_tabs() };
        let toggle_glyph = if s.tab_layout.vertical { &ic::LAYOUT_BOTTOM } else { &ic::LAYOUT_LEFT };
        let mut controls = row().h(48.).center_y().pr(end + 2.).gap(2.).child(self.glyph(t::open_a_pdf(), &ic::PLUS, |s| s.request_open_tab()));
        if MobileView::tablet_landscape(s.window) {
            controls = controls.child(self.glyph(toggle_label, toggle_glyph, |s| s.toggle_vertical_tabs()));
        }
        el().key("tab-strip").absolute(0., top + if h < 440. { 48. } else { 56. }).size(w, 48.).fill(k.c.bg_base).role("navigation").label(t::tabs()).child(scroll).child(controls).child(el().absolute(0., 47.).size(w - left - right, 1.).fill(k.c.border_base))
    }
}
