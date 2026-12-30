import QuartzCore
import SwiftUI
import UniformTypeIdentifiers

/// The camera (docs: the scanner's design): always dark; a 3:4 preview under a 48-point top bar
/// (Close, where the pages go, the torch), the page found outlined in white, one pill of guidance,
/// tips or the page just added; below, the pages so far, the shutter (always live; Auto's arc
/// fills round it as a steady page is about to be taken) and Auto · Manual. On iPad the controls
/// stand at the side. Nothing fades or slides; the arc is the one thing that moves.
struct ScanScreen: View {
    @Bindable var model: ScanModel
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.scenePhase) private var phase

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if sizeClass == .regular {
                HStack(spacing: 0) {
                    VStack(spacing: 0) {
                        TopBar(model: model).dynamicTypeSize(...DynamicTypeSize.accessibility1)
                        Spacer(minLength: 0)
                        CameraPreview(model: model)
                        Spacer(minLength: 0)
                    }
                    VStack(spacing: 40) {
                        AutoControl(model: model).dynamicTypeSize(...DynamicTypeSize.xLarge)
                        Shutter(model: model)
                        PageStack(model: model).dynamicTypeSize(...DynamicTypeSize.xxLarge)
                    }
                    .frame(width: 140)
                    .frame(maxHeight: .infinity)
                }
            } else {
                VStack(spacing: 0) {
                    TopBar(model: model).dynamicTypeSize(...DynamicTypeSize.accessibility1)
                    CameraPreview(model: model)
                    HStack(spacing: 14) {
                        PageStack(model: model).dynamicTypeSize(...DynamicTypeSize.xxLarge).frame(maxWidth: .infinity)
                        Shutter(model: model).frame(width: 84)
                        AutoControl(model: model).dynamicTypeSize(...DynamicTypeSize.xLarge).frame(maxWidth: .infinity)
                    }
                    .frame(maxHeight: .infinity)
                }
            }
            // Behind the review: the camera, dimmed.
            if model.reviewing { Color.black.opacity(0.45).ignoresSafeArea().allowsHitTesting(false) }
        }
        .environment(\.colorScheme, .dark)
        .statusBarHidden()
        .onAppear { model.start() }
        .onChange(of: phase) { _, p in
            if p == .background { model.pause() } else if p == .active { model.resume() }
        }
        .sheet(isPresented: $model.reviewing) {
            ReviewSheet(model: model)
                .presentationDetents([.large])
                .presentationSizing(.form.fitted(horizontal: sizeClass == .regular, vertical: sizeClass == .regular))
                .interactiveDismissDisabled()
        }
    }
}

/// Close (the scan kept), where the pages go, the torch.
private struct TopBar: View {
    @Bindable var model: ScanModel
    /// The design's sizes at the default text size, scaled with the reader's.
    @ScaledMetric(relativeTo: .headline) private var title: CGFloat = 16
    @ScaledMetric(relativeTo: .subheadline) private var smaller: CGFloat = 14

    var body: some View {
        ZStack {
            ViewThatFits(in: .horizontal) {
                Text(model.destination).font(.system(size: title, weight: .semibold)).lineLimit(1)
                Text(model.destination).font(.system(size: smaller, weight: .semibold)).lineLimit(2).multilineTextAlignment(.center)
            }
            .foregroundStyle(.white)
            .padding(.horizontal, 60)
            .accessibilityShowsLargeContentViewer { Text(model.destination) }
            HStack {
                GlassIcon(symbol: "xmark", label: Strings.close) { model.close() }
                Spacer()
                let hasTorch = model.source?.hasTorch == true
                Button { model.torch.toggle() } label: {
                    Image(systemName: model.torch ? "bolt.fill" : "bolt.slash")
                        .font(.system(size: 17, weight: .semibold))
                        .foregroundStyle(model.torch ? AnyShapeStyle(Color(white: 0.086)) : AnyShapeStyle(.primary))
                        .frame(width: 44, height: 44)
                        // On: a white disc of its own; off: a surface.
                        .background { if model.torch { Circle().fill(Color(white: 0.98)) } }
                        .surface(in: .circle, interactive: true, glass: !model.torch)
                        .contentShape(.circle)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(Strings.torch)
                .accessibilityAddTraits(model.torch ? .isSelected : [])
                // Its place kept where there's no torch.
                .opacity(hasTorch ? 1 : 0)
                .allowsHitTesting(hasTorch)
                .accessibilityHidden(!hasTorch)
            }
        }
        .padding(.horizontal, 16)
        .frame(minHeight: 48)
    }
}

/// A round glass button: an icon, a 44-point target, a name for VoiceOver.
struct GlassIcon: View {
    let symbol: String
    let label: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 17, weight: .semibold))
                .frame(width: 44, height: 44)
                .surface(in: .circle, interactive: true)
                .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
    }
}

/// The 3:4 preview: the camera's picture, the page outlined, the pill near its bottom; or what's
/// wrong with the camera, and what to do.
private struct CameraPreview: View {
    @Bindable var model: ScanModel

    var body: some View {
        Color.black
            .aspectRatio(3 / 4, contentMode: .fit)
            .overlay {
                switch model.access {
                case .allowed:
                    if let source = model.source { SourceView(view: source.preview) }
                case .denied:
                    Problem(text: Strings.cameraOff) {
                        Button(Strings.openSettings) {
                            if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                        }
                        .buttonStyle(.glass)
                    }
                case .failed:
                    Problem(text: Strings.cameraFailed) { EmptyView() }
                case .asking:
                    EmptyView()
                }
            }
            .overlay { Outline(model: model) }
            .overlay(alignment: .bottom) {
                if model.access == .allowed {
                    GeometryReader { g in
                        GuidancePill(model: model, maxWidth: g.size.width - 32).dynamicTypeSize(...DynamicTypeSize.accessibility2)
                            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                            .padding(.bottom, 18)
                    }
                }
            }
            .clipped()
    }
}

/// The source's own view (the camera's preview layer, or a debug still), in the box it's given.
private struct SourceView: UIViewRepresentable {
    let view: UIView
    func makeUIView(context: Context) -> UIView { view }
    func updateUIView(_ uiView: UIView, context: Context) {}
    func sizeThatFits(_ proposal: ProposedViewSize, uiView: UIView, context: Context) -> CGSize? { proposal.replacingUnspecifiedDimensions() }
}

private struct Problem<Action: View>: View {
    let text: String
    @ViewBuilder let action: Action

    var body: some View {
        VStack(spacing: 16) {
            Text(text).font(.body).foregroundStyle(.white).multilineTextAlignment(.center)
            action
        }
        .padding(32)
    }
}

/// The page found: a white line with a dark halo and a faint white fill, on its corners as the
/// detector has them, every frame, no fade. Its own view, so a frame redraws only this.
private struct Outline: View {
    let model: ScanModel

    var body: some View {
        GeometryReader { g in
            if let quad = model.quad {
                let p = quad.points.map { CGPoint(x: $0.x * g.size.width, y: $0.y * g.size.height) }
                let shape = Path { $0.addLines(p); $0.closeSubpath() }
                shape.fill(.white.opacity(0.12))
                shape.stroke(.black.opacity(0.45), style: StrokeStyle(lineWidth: 8, lineJoin: .round))
                shape.stroke(.white, style: StrokeStyle(lineWidth: 3, lineJoin: .round))
            }
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
        .transaction { $0.animation = nil }
    }
}

/// One line of guidance, a tip, the page just added, or what wasn't kept (the warning circle in the
/// danger colour before it, Close, and no time: it stays till closed or a page is kept); with a
/// button (Turn on light, Undo, Close) after a divider; on two rows where the two don't fit on one.
/// Changes in place, no fade. One that goes on its own drains its time along its foot, held while
/// a finger or VoiceOver is on it.
private struct GuidancePill: View {
    let model: ScanModel
    let maxWidth: CGFloat
    @ScaledMetric(relativeTo: .subheadline) private var size: CGFloat = 15
    @State private var touched = false
    @AccessibilityFocusState private var onText: Bool
    @AccessibilityFocusState private var onAction: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let pill = model.pill
        ViewThatFits(in: .horizontal) {
            oneRow(pill).fixedSize()
            twoRows(pill)
        }
        .frame(maxWidth: max(maxWidth, 120))
        .transaction { $0.animation = nil }
        .simultaneousGesture(DragGesture(minimumDistance: 0).onChanged { _ in touched = true }.onEnded { _ in touched = false })
        .onChange(of: touched || onText || onAction) { _, held in model.hold(held) }
    }

    private func label(_ pill: ScanModel.Pill) -> some View {
        HStack(spacing: 6) {
            if pill.error { Image(systemName: "exclamationmark.circle").foregroundStyle(Color(.danger)).accessibilityHidden(true) }
            Text(pill.text).accessibilityFocused($onText)
        }
        .font(.system(size: size, weight: .semibold))
    }

    @ViewBuilder private var drain: some View {
        if let c = model.countdown, !reduceMotion {
            Drain(life: c.life, paused: c.held) { c.remaining(CACurrentMediaTime()) }
        }
    }

    @ViewBuilder private func action(_ pill: ScanModel.Pill) -> some View {
        if let title = Self.title(pill.action) {
            Button { model.act(pill.action) } label: {
                Text(title).font(.system(size: size, weight: .bold))
                    .frame(minHeight: 36)
                    .contentShape(Rectangle().inset(by: -4))
            }
            .buttonStyle(.plain)
            .accessibilityFocused($onAction)
            .accessibilityIdentifier("scan-pill-action")
        }
    }

    private static func title(_ a: ScanModel.Pill.Action) -> String? {
        switch a {
        case .none: nil
        case .light: Strings.tipDarkAction
        case .undo: Strings.undo
        case .close: Strings.close
        }
    }

    private func oneRow(_ pill: ScanModel.Pill) -> some View {
        HStack(spacing: 0) {
            label(pill).lineLimit(1)
            if Self.title(pill.action) != nil {
                Rectangle().fill(.primary.opacity(0.3)).frame(width: 1, height: 18).padding(.horizontal, 12).accessibilityHidden(true)
                action(pill)
            }
        }
        .padding(.horizontal, 16)
        .frame(minHeight: 36)
        .overlay(alignment: .bottom) { drain }
        .surface(in: .rect(cornerRadius: 18))
    }

    private func twoRows(_ pill: ScanModel.Pill) -> some View {
        VStack(spacing: 0) {
            label(pill).lineLimit(2).multilineTextAlignment(.center).padding(.bottom, 8)
            if Self.title(pill.action) != nil {
                Rectangle().fill(.primary.opacity(0.2)).frame(height: 1).padding(.horizontal, -18).accessibilityHidden(true)
                action(pill).frame(maxWidth: .infinity).padding(.top, 2)
            }
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 10)
        .overlay(alignment: .bottom) { drain }
        .surface(in: .rect(cornerRadius: 18))
    }
}

/// The shutter, 84 points: a white ring and disc (pressed, light grey). With Auto and a page held
/// still the ring's track dims and a white arc fills it from 12 o'clock as the detector's progress
/// towards steady; the page is taken when it's full.
private struct Shutter: View {
    let model: ScanModel

    var body: some View {
        Button { model.capture() } label: { EmptyView() }
            .buttonStyle(ShutterStyle(progress: model.progress))
            .accessibilityLabel(Strings.capturePage)
            .accessibilityIdentifier("scan-shutter")
    }
}

private struct ShutterStyle: ButtonStyle {
    let progress: Double

    func makeBody(configuration: Configuration) -> some View {
        ZStack {
            Circle().stroke(.white.opacity(progress > 0 ? 0.3 : 1), lineWidth: 4).frame(width: 78, height: 78)
            if progress > 0 {
                Circle()
                    .trim(from: 0, to: min(1, progress))
                    .stroke(.white, style: StrokeStyle(lineWidth: 4, lineCap: .round))
                    .rotationEffect(.degrees(-90))
                    .frame(width: 78, height: 78)
                    // From one frame's progress to the next (about 15 a second), smoothly.
                    .animation(.linear(duration: 1.0 / 15), value: progress)
            }
            Circle().fill(configuration.isPressed ? Color(white: 0.86) : .white).frame(width: 66, height: 66)
        }
        .frame(width: 84, height: 84)
        .contentShape(.circle)
    }
}

/// Auto · Manual: both words always there, the chosen one filled white; a tap anywhere switches.
private struct AutoControl: View {
    @Bindable var model: ScanModel
    @ScaledMetric(relativeTo: .footnote) private var segment: CGFloat = 13

    var body: some View {
        Button { model.auto.toggle() } label: {
            HStack(spacing: 0) {
                segment(Strings.auto, on: model.auto)
                segment(Strings.manual, on: !model.auto)
            }
            .padding(3)
            .surface(in: .capsule)
            .frame(minHeight: 36)
            .fixedSize(horizontal: false, vertical: true)
        }
        .buttonStyle(.plain)
        .accessibilityShowsLargeContentViewer { Text(Strings.autoCapture) }
        // For VoiceOver one switch, "Auto-capture", on or off.
        .accessibilityRepresentation {
            Toggle(Strings.autoCapture, isOn: $model.auto)
                .accessibilityValue(model.auto ? Strings.on : Strings.off)
        }
        .accessibilityIdentifier("scan-auto")
    }

    private func segment(_ title: String, on: Bool) -> some View {
        Text(title)
            .font(.system(size: segment, weight: .semibold))
            .lineLimit(1)
            .minimumScaleFactor(0.7)
            // On: the white segment's own dark words; off: the surface's, a touch fainter.
            .foregroundStyle(on ? AnyShapeStyle(Color(white: 0.086)) : AnyShapeStyle(.primary.opacity(0.86)))
            .padding(.horizontal, 12)
            .frame(minHeight: 30)
            .background {
                if on { RoundedRectangle(cornerRadius: 15).fill(.white).shadow(color: .black.opacity(0.25), radius: 1.5, y: 1) }
            }
    }
}

/// The last three pages, fanned, and how many; it opens the review.
private struct PageStack: View {
    let model: ScanModel
    @ScaledMetric(relativeTo: .caption) private var count: CGFloat = 12.5

    var body: some View {
        let pages = model.draft.pages
        if pages.isEmpty {
            Color.clear.frame(width: 64, height: 96)
        } else {
            Button { model.reviewing = true } label: {
                VStack(spacing: 8) {
                    ZStack {
                        let last = Array(pages.suffix(3))
                        let turns: [Double] = Array([-7, 5, 0].suffix(last.count))
                        ForEach(Array(last.enumerated()), id: \.element.id) { i, p in
                            Group {
                                if let t = model.thumbs[p.id] { Image(uiImage: t).resizable().aspectRatio(contentMode: .fill) } else { Color.white }
                            }
                            .frame(width: 52, height: 68)
                            .clipped()
                            .background(.white)
                            .overlay(Rectangle().strokeBorder(.black.opacity(0.3), lineWidth: 0.5))
                            .shadow(color: .black.opacity(0.4), radius: 3, y: 2)
                            .rotationEffect(.degrees(turns[i]))
                        }
                    }
                    .frame(width: 64, height: 72)
                    Text(Strings.pageCount(pages.count))
                        .font(.system(size: count, weight: .semibold))
                        .lineLimit(1)
                        .minimumScaleFactor(0.7)
                        .monospacedDigit()
                        .foregroundStyle(.white.opacity(0.85))
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Strings.pagesCaptured(pages.count))
            .accessibilityIdentifier("scan-pages")
        }
    }
}

// MARK: - Review

/// The review, over the camera (still running under it, not looked at): "N pages" and their size,
/// Keep scanning, the pages in a strip (dragged to reorder), the selected one in a fixed 3:4 box,
/// its actions (Crop, Rotate, Retake, More), its colour mode, and Save as PDF (or Add N pages to
/// name). Follows light and dark. On iPad: a form sheet in three columns.
struct ReviewSheet: View {
    @Bindable var model: ScanModel
    /// Save as PDF's sheet: the name it offers.
    @State private var naming: String?
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var selected: UUID?
    @State private var dragging: UUID?
    /// The size line's last total (kept while a page is made again).
    @State private var total = 0

    private var pages: [ScanPage] { model.draft.pages }
    private var current: ScanPage? { pages.first { $0.id == selected } ?? pages.last }

    var body: some View {
        Group {
            if sizeClass == .regular { wide } else { narrow }
        }
        .background(Color(.bgBase))
        .fullScreenCover(item: $model.cropping) { CornerEditor(model: model, page: $0) }
        .fullScreenCover(item: $model.brushing) { MarginBrushEditor(model: model, page: $0) }
        .onAppear { updateTotal() }
        .onChange(of: pages.map(\.sizes)) { updateTotal() }
        .onChange(of: pages.map(\.mode)) { updateTotal() }
    }

    private func updateTotal() {
        if pages.allSatisfy({ $0.size > 0 }) { total = pages.reduce(0) { $0 + $1.size } }
    }

    private var narrow: some View {
        VStack(spacing: 0) {
            header
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 12) { ForEach(Array(pages.enumerated()), id: \.element.id) { i, p in thumb(p, i, width: 54, height: 70) } }
                    .padding(.horizontal, 20)
                    .padding(.vertical, 6)
            }
            .fixedSize(horizontal: false, vertical: true)
            if let page = current {
                PageBox(model: model, page: page)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .padding(.vertical, 12)
                if model.thumbHints.contains(page.id) {
                    HStack(spacing: 10) {
                        Image(systemName: "hand.raised.fill")
                            .foregroundStyle(.orange)
                        Text(Strings.thumbOverText)
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(.primary)
                        Spacer()
                        Button(Strings.retake) { model.retake(page) }
                            .font(.system(size: 12, weight: .semibold))
                            .padding(.horizontal, 12)
                            .padding(.vertical, 5)
                            .onPrimaryInk()
                            .primaryBackground(in: .rect(cornerRadius: 7))
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(Color.orange.opacity(0.14), in: .rect(cornerRadius: 10))
                    .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color.orange.opacity(0.4), lineWidth: 0.5))
                    .padding(.horizontal, 20)
                    .padding(.bottom, 6)
                }
                HStack(spacing: 5) { actions(page, rows: false) }
                    .padding(.bottom, 10)
                ModeControl(mode: mode(page), sizes: page.sizes, dark: false)
                    .padding(.horizontal, 20)
                    .padding(.bottom, 14)
            } else {
                Spacer()
            }
            saveButton.padding(.horizontal, 20).padding(.bottom, 16)
        }
    }

    private var wide: some View {
        VStack(spacing: 0) {
            header
            HStack(spacing: 0) {
                ScrollView(.vertical, showsIndicators: false) {
                    VStack(spacing: 14) { ForEach(Array(pages.enumerated()), id: \.element.id) { i, p in thumb(p, i, width: 64, height: 83) } }
                        .padding(.vertical, 8)
                        .frame(maxWidth: .infinity)
                }
                .frame(width: 112)
                Rectangle().fill(Color(.border)).frame(width: 1)
                if let page = current {
                    PageBox(model: model, page: page)
                        .frame(maxWidth: 390, maxHeight: 518)
                        .padding(.horizontal, 12)
                        .frame(maxWidth: .infinity)
                    VStack(alignment: .leading, spacing: 0) {
                        actions(page, rows: true)
                        ModeControl(mode: mode(page), sizes: page.sizes, dark: false).padding(.top, 10)
                        Spacer(minLength: 0)
                        saveButton
                    }
                    .padding(EdgeInsets(top: 8, leading: 20, bottom: 24, trailing: 20))
                    .frame(width: 300)
                }
            }
        }
        // A narrow iPad window can present the form as a full-height sheet.
        // Let the preview shrink between the columns and keep Save at the bottom.
        .frame(idealWidth: 880, idealHeight: 700)
    }

    /// "N pages", the size line (or what went wrong), Keep scanning.
    private var header: some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 2) {
                Text(Strings.pageCount(pages.count)).font(.system(size: 22, weight: .bold)).foregroundStyle(Color(.accent))
                Group {
                    if let problem = model.problem ?? (model.saveFailed ? Strings.scanNotSaved(pages.count) : nil) {
                        Label(problem, systemImage: "exclamationmark.circle").foregroundStyle(Color(.danger))
                    } else {
                        Text(Strings.scanSize(Self.bytes(total))).foregroundStyle(Color(.textMuted)).opacity(total > 0 ? 1 : 0)
                    }
                }
                .font(.system(size: 13))
                .monospacedDigit()
                .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 12)
            Button { model.reviewing = false } label: {
                HStack(spacing: 7) {
                    Image(systemName: "camera").font(.system(size: 18)).foregroundStyle(Color(.icon))
                    Text(Strings.keepScanning).font(.system(size: 15, weight: .semibold)).foregroundStyle(Color(.accent))
                }
                .padding(.horizontal, 14)
                .frame(height: 40)
                .background(Color(.buttonNeutral), in: .rect(cornerRadius: 10))
                .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color(.buttonNeutralRing), lineWidth: 0.5))
                .shadow(color: Color(.buttonNeutralShadow), radius: 1, y: 1)
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("Keep scanning")
        }
        .padding(EdgeInsets(top: 10, leading: 20, bottom: 14, trailing: 20))
    }

    /// In the app's language (as All PDFs' sizes), not the device region's.
    static func bytes(_ n: Int) -> String { Int64(n).formatted(.byteCount(style: .file).locale(Strings.locale)) }

    private func mode(_ page: ScanPage) -> Binding<ScanMode> {
        Binding(get: { page.mode }, set: { m in
            var p = page
            p.mode = m
            model.update(p)
        })
    }

    private func thumb(_ p: ScanPage, _ i: Int, width: CGFloat, height: CGFloat) -> some View {
        let on = p.id == current?.id
        return Button { selected = p.id } label: {
            VStack(spacing: 6) {
                Group {
                    if let t = model.thumbs[p.id] { Image(uiImage: t).resizable().aspectRatio(contentMode: .fit) } else { Color.white }
                }
                .frame(width: width, height: height)
                .background(.white)
                .overlay(Rectangle().strokeBorder(.black.opacity(0.18), lineWidth: 0.5))
                .overlay { if on { RoundedRectangle(cornerRadius: 3).strokeBorder(Color(.accent), lineWidth: 2).padding(-5) } }
                Text("\(i + 1)").font(.system(size: 12, weight: on ? .bold : .regular)).monospacedDigit().foregroundStyle(on ? Color(.accent) : Color(.textFaint))
            }
            .frame(minWidth: 44, minHeight: 44)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(p.size > 0 ? Strings.scannedPage(i + 1, Self.bytes(p.size)) : Strings.page(i + 1))
        .accessibilityAddTraits(on ? .isSelected : [])
        .onDrag {
            dragging = p.id
            return NSItemProvider(object: p.id.uuidString as NSString)
        }
        .onDrop(of: [.text], delegate: Reorder(target: p.id, dragging: $dragging, model: model))
    }

    /// Crop, Rotate, Retake, More (Move left, Move right, then Delete page, red, last): plain
    /// buttons in a row, or (iPad's side panel) rows.
    @ViewBuilder private func actions(_ page: ScanPage, rows: Bool) -> some View {
        let i = pages.firstIndex { $0.id == page.id } ?? 0
        PageAction(title: Strings.crop, symbol: "crop", row: rows) { model.cropping = page }
        PageAction(title: Strings.rotate, symbol: "rotate.right", row: rows) {
            var p = page
            p.turns = (p.turns + 1) % 4
            model.update(p)
        }
        PageAction(title: Strings.retake, symbol: "arrow.triangle.2.circlepath.camera", row: rows) { model.retake(page) }
        Menu {
            if i > 0 { Button(Strings.moveLeft, systemImage: "arrow.left") { model.move(page, by: -1) } }
            if i + 1 < pages.count { Button(Strings.moveRight, systemImage: "arrow.right") { model.move(page, by: 1) } }
            Button(Strings.cleanMargin, systemImage: "paintbrush.pointed") { model.brushing = page }
            Divider()
            Button(Strings.deletePage, systemImage: "trash", role: .destructive) { model.remove(page) }
        } label: {
            PageActionLabel(title: Strings.more, symbol: "ellipsis", row: rows)
        }
        // As written, whichever way it opens: Delete page last.
        .menuOrder(.fixed)
        .buttonStyle(PressedStyle(row: rows))
    }

    private var saveButton: some View {
        Button { if model.draft.target.entry == nil { naming = WindowModel.newScanName() } else { model.save() } } label: {
            ZStack {
                Text(model.draft.target.name.map { Strings.addPages(pages.count, $0) } ?? Strings.saveAsPdf)
                    .font(.system(size: 17, weight: .semibold))
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .opacity(model.saving ? 0 : 1)
                if model.saving { ProgressView().onPrimaryTint() }
            }
            .onPrimaryInk()
            .frame(maxWidth: .infinity, minHeight: 50)
            .primaryBackground(in: .rect(cornerRadius: 12))
            .overlay(alignment: .top) { DarkTopLine() }
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        // Its name first: when it was made, to keep or type over.
        .sheet(isPresented: Binding(get: { naming != nil }, set: { if !$0 { naming = nil } })) {
            NameSheet(title: Strings.saveAsPdf, action: Strings.save, ext: "pdf", name: naming ?? "", taken: WindowModel.scanExists, keepBoth: WindowModel.freeScanName) { name, _ in
                model.save(as: name)
            }
        }
    }
}

/// In dark, a faint line along a contrast button's top.
private struct DarkTopLine: View {
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        if scheme == .dark {
            RoundedRectangle(cornerRadius: 12).strokeBorder(.white.opacity(0.12), lineWidth: 0.5).mask(alignment: .top) { Rectangle().frame(height: 2) }
        }
    }
}

/// The selected page in a fixed 3:4 box: the page as it'll be (a ring and a soft shadow; in dark a
/// faint light ring), or its photo while it's first made; "Straightening…" in the corner while it's
/// made. The box never changes size.
private struct PageBox: View {
    let model: ScanModel
    let page: ScanPage
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        Color.clear
            .aspectRatio(3 / 4, contentMode: .fit)
            .overlay {
                if let p = model.pictures[page.id] ?? model.photos[page.id] {
                    Image(uiImage: p).resizable().aspectRatio(contentMode: .fit)
                        .overlay(Rectangle().strokeBorder(scheme == .dark ? .white.opacity(0.12) : .black.opacity(0.18), lineWidth: 0.5))
                        .shadow(color: .black.opacity(scheme == .dark ? 0 : 0.14), radius: 7, y: 4)
                }
            }
            .overlay(alignment: .topLeading) {
                if model.processing.contains(page.id) {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.mini).frame(width: 14, height: 14)
                        Text(Strings.straightening).font(.system(size: 12.5, weight: .semibold))
                    }
                    .padding(.horizontal, 10)
                    .frame(height: 28)
                    .surface(in: .rect(cornerRadius: 14))
                    .padding(10)
                }
            }
            .onTapGesture { model.cropping = page }
            .accessibilityElement()
            .accessibilityLabel(Strings.page((model.draft.pages.firstIndex { $0.id == page.id } ?? 0) + 1))
            .accessibilityAddTraits(.isButton)
            .accessibilityAction { model.cropping = page }
            .transaction { $0.animation = nil }
            .task(id: page.id) { model.want(page) }
    }
}

/// A page dragged in the strip: the others make way as it passes over them.
private struct Reorder: DropDelegate {
    let target: UUID
    @Binding var dragging: UUID?
    let model: ScanModel

    func dropEntered(info: DropInfo) {
        let pages = model.draft.pages
        guard let d = dragging, d != target, let from = pages.firstIndex(where: { $0.id == d }), let to = pages.firstIndex(where: { $0.id == target }), let page = pages.first(where: { $0.id == d }) else { return }
        model.move(page, by: to - from)
    }

    func dropUpdated(info: DropInfo) -> DropProposal? { DropProposal(operation: .move) }

    func performDrop(info: DropInfo) -> Bool {
        dragging = nil
        return true
    }
}

/// One of a page's actions: 76 × 56, its icon over its name, no border or fill (pressed: a layer).
private struct PageAction: View {
    let title: String
    let symbol: String
    let row: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) { PageActionLabel(title: title, symbol: symbol, row: row) }
            .buttonStyle(PressedStyle(row: row))
    }
}

private struct PageActionLabel: View {
    let title: String
    let symbol: String
    let row: Bool

    var body: some View {
        if row {
            HStack(spacing: 12) {
                Image(systemName: symbol).font(.system(size: 22)).foregroundStyle(Color(.icon)).frame(width: 26)
                Text(title).font(.system(size: 15)).foregroundStyle(Color(.accent))
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 10)
            .frame(height: 44)
            .contentShape(.rect)
        } else {
            VStack(spacing: 4) {
                Image(systemName: symbol).font(.system(size: 22)).foregroundStyle(Color(.icon))
                Text(title).font(.system(size: 12, weight: .semibold)).foregroundStyle(Color(.accent)).lineLimit(1).minimumScaleFactor(0.8)
            }
            .frame(width: 76, height: 56)
            .contentShape(.rect)
        }
    }
}

private struct PressedStyle: ButtonStyle {
    let row: Bool

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(configuration.isPressed ? Color(.layer02) : .clear, in: .rect(cornerRadius: row ? 10 : 12))
    }
}

/// Auto, Text or Colour, each with the size it makes of the page under it (sizes keep their place
/// and last value while the page is made again). A radio group for VoiceOver. In the corner
/// editor: dark, without sizes.
private struct ModeControl: View {
    @Binding var mode: ScanMode
    let sizes: [Int]
    let dark: Bool
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let isDark = dark || scheme == .dark
        HStack(spacing: 0) {
            ForEach(ScanMode.allCases, id: \.self) { m in
                let on = m == mode
                let size = sizes.indices.contains(m.rawValue) ? sizes[m.rawValue] : 0
                Button { mode = m } label: {
                    VStack(spacing: 2) {
                        Text(m.name).font(.system(size: 14, weight: .semibold)).foregroundStyle(on ? Color(.accent) : Color(.textMuted))
                        if !dark {
                            Text(size > 0 ? ReviewSheet.bytes(size) : "0 kB")
                                .font(.system(size: 12, weight: .medium))
                                .monospacedDigit()
                                .foregroundStyle(on ? Color(.textMuted) : Color(.textFaint))
                                .opacity(size > 0 ? 1 : 0)
                        }
                    }
                    .frame(maxWidth: .infinity, minHeight: 48)
                    .background {
                        if on {
                            RoundedRectangle(cornerRadius: 9).fill(isDark ? Color(.layer03) : Color(.bgBase))
                                .overlay(RoundedRectangle(cornerRadius: 9).strokeBorder(Color(.border), lineWidth: 0.5))
                                .shadow(color: .black.opacity(0.12), radius: 1.5, y: 1)
                        }
                    }
                    .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(size > 0 && !dark ? "\(m.name), \(ReviewSheet.bytes(size))" : m.name)
                .accessibilityAddTraits(on ? .isSelected : [])
            }
        }
        .padding(3)
        .background(isDark ? Color(.layer01) : Color(.layer02), in: .rect(cornerRadius: 12))
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Strings.colourModeLabel)
        .transaction { $0.animation = nil }
    }
}

// MARK: - Corners

/// A page's corners on its photo (always dark): 26-point corner handles and edge handles (an edge
/// dragged moves both its corners), a 2× loupe beside the finger, the colour mode, Reset (back to
/// where the corners were found) and Done; Close lets the changes go.
struct CornerEditor: View {
    let model: ScanModel
    @State private var page: ScanPage
    @State private var photo: UIImage?
    @State private var held: Int?
    @State private var edgeStart: Quad?
    @State private var finger: CGPoint?
    @Environment(\.dismiss) private var dismiss

    init(model: ScanModel, page: ScanPage) {
        self.model = model
        _page = State(initialValue: page)
    }

    private var number: Int { (model.draft.pages.firstIndex { $0.id == page.id } ?? 0) + 1 }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            VStack(spacing: 0) {
                ZStack {
                    Text(Strings.page(number)).font(.system(size: 16, weight: .semibold)).foregroundStyle(.white)
                    HStack {
                        GlassIcon(symbol: "xmark", label: Strings.cancel) { dismiss() }
                        Spacer()
                        GlassIcon(symbol: "rotate.right", label: Strings.rotate) { page.turns = (page.turns + 1) % 4 }
                    }
                }
                .padding(.horizontal, 16)
                .frame(height: 48)
                picture
                Spacer(minLength: 14)
                VStack(spacing: 14) {
                    ModeControl(mode: $page.mode, sizes: [], dark: true)
                    HStack(spacing: 12) {
                        Button { page.corners = page.found } label: {
                            Text(Strings.reset).font(.system(size: 17, weight: .semibold)).foregroundStyle(.white)
                                .frame(maxWidth: .infinity, minHeight: 50)
                                .background(Color(.buttonNeutral), in: .rect(cornerRadius: 12))
                                .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.buttonNeutralRing), lineWidth: 0.5))
                        }
                        .buttonStyle(.plain)
                        Button {
                            model.update(page)
                            dismiss()
                        } label: {
                            Text(Strings.done).font(.system(size: 17, weight: .semibold)).onPrimaryInk()
                                .frame(maxWidth: .infinity, minHeight: 50)
                                .primaryBackground(in: .rect(cornerRadius: 12))
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("crop-done")
                    }
                }
                .padding(.horizontal, 20)
                .padding(.bottom, 40)
                .frame(maxWidth: 560)
            }
        }
        .environment(\.colorScheme, .dark)
        .statusBarHidden()
        .task {
            model.draft.photo(page.id) { url in
                guard let url else { return }
                Task { photo = await Task.detached(priority: .userInitiated) { ScanImages.photo(url, maxSide: 2000) }.value }
            }
        }
    }

    private var picture: some View {
        let names = [Strings.cornerTopLeft, Strings.cornerTopRight, Strings.cornerBottomRight, Strings.cornerBottomLeft]
        return Color.clear
            .aspectRatio(photo.map { $0.size.width / max($0.size.height, 1) } ?? 3 / 4, contentMode: .fit)
            .overlay { if let photo { Image(uiImage: photo).resizable() } }
            .overlay {
                GeometryReader { g in
                    let p = page.corners.points.map { CGPoint(x: $0.x * g.size.width, y: $0.y * g.size.height) }
                    let shape = Path { $0.addLines(p); $0.closeSubpath() }
                    Path { $0.addRect(CGRect(origin: .zero, size: g.size)); $0.addPath(shape) }
                        .fill(.black.opacity(0.5), style: FillStyle(eoFill: true))
                    shape.stroke(.white, lineWidth: 2)
                    ForEach(0..<4, id: \.self) { i in
                        edge(i, p, g.size)
                    }
                    ForEach(0..<4, id: \.self) { i in
                        ZStack {
                            if held == i {
                                Circle().stroke(.white, lineWidth: 2).frame(width: 12, height: 12)
                            } else {
                                Circle().fill(.white).frame(width: 26, height: 26)
                                    .overlay(Circle().stroke(.black.opacity(0.25), lineWidth: 1))
                                    .shadow(color: .black.opacity(0.45), radius: 3, y: 2)
                            }
                        }
                        .frame(width: 48, height: 48)
                        .contentShape(Rectangle())
                        .position(p[i])
                        .gesture(DragGesture(minimumDistance: 0, coordinateSpace: .named("photo"))
                            .onChanged { v in
                                held = i
                                finger = v.location
                                page.corners.points[i] = clamp(CGPoint(x: v.location.x / g.size.width, y: v.location.y / g.size.height))
                            }
                            .onEnded { _ in
                                held = nil
                                finger = nil
                            })
                        .accessibilityElement()
                        .accessibilityLabel(names[i])
                        .accessibilityAdjustableAction { d in nudge(i, out: d == .increment) }
                    }
                    if let f = finger, let photo {
                        // 86 up and to the right of the finger; turned back inside where it would leave.
                        let x = f.x + 86 + 54 > g.size.width ? f.x - 86 : f.x + 86
                        let y = f.y - 86 - 54 < 0 ? f.y + 86 : f.y - 86
                        Loupe(image: photo, at: CGPoint(x: f.x / g.size.width, y: f.y / g.size.height), size: g.size).position(x: x, y: y)
                    }
                }
                .coordinateSpace(name: "photo")
            }
            .frame(maxWidth: .infinity)
    }

    /// Edge `i` (from corner i to the next): a white pill across it at its middle; dragged, the edge's
    /// two corners move together.
    private func edge(_ i: Int, _ p: [CGPoint], _ size: CGSize) -> some View {
        let a = p[i], b = p[(i + 1) % 4]
        let angle = atan2(b.y - a.y, b.x - a.x)
        return Capsule().fill(.white).frame(width: 26, height: 8)
            .shadow(color: .black.opacity(0.45), radius: 3, y: 2)
            .rotationEffect(.radians(Double(angle) + .pi / 2))
            .frame(width: 44, height: 44)
            .contentShape(Rectangle())
            .position(x: (a.x + b.x) / 2, y: (a.y + b.y) / 2)
            .gesture(DragGesture(minimumDistance: 0, coordinateSpace: .named("photo"))
                .onChanged { v in
                    let start = edgeStart ?? page.corners
                    edgeStart = start
                    finger = v.location
                    let dx = v.translation.width / size.width, dy = v.translation.height / size.height
                    for j in [i, (i + 1) % 4] {
                        page.corners.points[j] = clamp(CGPoint(x: start.points[j].x + dx, y: start.points[j].y + dy))
                    }
                }
                .onEnded { _ in
                    edgeStart = nil
                    finger = nil
                })
            .accessibilityHidden(true)
    }

    private func clamp(_ p: CGPoint) -> CGPoint { CGPoint(x: min(max(p.x, 0), 1), y: min(max(p.y, 0), 1)) }

    /// VoiceOver's swipe up or down: the corner a little out from the page's middle, or in.
    private func nudge(_ i: Int, out: Bool) {
        let c = page.corners.points.reduce(CGPoint.zero) { CGPoint(x: $0.x + $1.x / 4, y: $0.y + $1.y / 4) }
        let p = page.corners.points[i], k: CGFloat = out ? 1.03 : 0.97
        page.corners.points[i] = clamp(CGPoint(x: c.x + (p.x - c.x) * k, y: c.y + (p.y - c.y) * k))
    }
}

/// What's under the finger, twice as large, in a 108-point circle with a cross at its middle.
private struct Loupe: View {
    let image: UIImage
    let at: CGPoint
    let size: CGSize

    var body: some View {
        let d: CGFloat = 108, k: CGFloat = 2
        Image(uiImage: image)
            .resizable()
            .frame(width: size.width * k, height: size.height * k)
            .offset(x: d / 2 - at.x * size.width * k, y: d / 2 - at.y * size.height * k)
            .frame(width: d, height: d, alignment: .topLeading)
            .clipShape(Circle())
            .overlay {
                ZStack {
                    Rectangle().fill(.white).frame(width: 1.5, height: 18)
                    Rectangle().fill(.white).frame(width: 18, height: 1.5)
                }
            }
            .overlay(Circle().stroke(.white, lineWidth: 3))
            .shadow(color: .black.opacity(0.5), radius: 8, y: 3)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
    }
}

/// Manual margin brush editor (unmerged owner review prototype): drag to paint over a thumb or
/// shadow in the margin; applies text-safe harmonic fill (0 printed-ink pixels touched).
struct MarginBrushEditor: View {
    let model: ScanModel
    let page: ScanPage
    @State private var strokes: [(radius: CGFloat, points: [CGPoint])] = []
    @State private var radius: CGFloat = 0.055
    @State private var busy = false
    @State private var guardedShare: Float?
    @Environment(\.dismiss) private var dismiss

    private var image: UIImage? { model.pictures[page.id] ?? model.thumbs[page.id] }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            VStack(spacing: 0) {
                ZStack {
                    Text(Strings.cleanMargin).font(.system(size: 16, weight: .semibold)).foregroundStyle(.white)
                    HStack {
                        GlassIcon(symbol: "xmark", label: Strings.cancel) { dismiss() }
                        Spacer()
                        Button(Strings.reset) {
                            strokes = []
                            guardedShare = nil
                            model.clearMargin(page)
                        }
                        .font(.system(size: 14, weight: .medium))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 6)
                        .background(Color.white.opacity(0.14), in: .rect(cornerRadius: 10))
                    }
                }
                .padding(.horizontal, 16)
                .frame(height: 48)

                ZStack(alignment: .bottom) {
                    GeometryReader { geo in
                        if let img = image {
                            let fit = fittedRect(img.size, in: geo.size)
                            ZStack(alignment: .topLeading) {
                                Image(uiImage: img)
                                    .resizable()
                                    .frame(width: fit.width, height: fit.height)
                                    .position(x: fit.midX, y: fit.midY)
                                Canvas { ctx, _ in
                                    for stroke in strokes {
                                        let r = stroke.radius * fit.width
                                        for pt in stroke.points {
                                            let rect = CGRect(x: fit.minX + pt.x * fit.width - r, y: fit.minY + pt.y * fit.height - r, width: r * 2, height: r * 2)
                                            ctx.fill(Path(ellipseIn: rect), with: .color(.orange.opacity(0.42)))
                                        }
                                    }
                                }
                            }
                            .contentShape(.rect)
                            .gesture(
                                DragGesture(minimumDistance: 0)
                                    .onChanged { val in
                                        let nx = min(max((val.location.x - fit.minX) / max(fit.width, 1), 0), 1)
                                        let ny = min(max((val.location.y - fit.minY) / max(fit.height, 1), 0), 1)
                                        let pt = CGPoint(x: nx, y: ny)
                                        if val.translation == .zero || strokes.isEmpty {
                                            strokes.append((radius: radius, points: [pt]))
                                        } else {
                                            strokes[strokes.count - 1].points.append(pt)
                                        }
                                    }
                            )
                        }
                    }
                    .padding(16)

                    if guardedShare != nil {
                        Text(Strings.textProtected)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 7)
                            .background(.black.opacity(0.72), in: .capsule)
                            .overlay(Capsule().strokeBorder(.white.opacity(0.2), lineWidth: 0.5))
                            .padding(.bottom, 22)
                    }
                }

                VStack(spacing: 12) {
                    HStack(spacing: 10) {
                        Text(Strings.brush).font(.system(size: 13, weight: .medium)).foregroundStyle(.white.opacity(0.85))
                        Slider(value: $radius, in: 0.025...0.11).tint(.orange)
                    }
                    HStack(spacing: 10) {
                        Button(Strings.clear) { strokes = [] }
                            .font(.system(size: 15, weight: .semibold)).foregroundStyle(.white)
                            .frame(maxWidth: .infinity, minHeight: 48)
                            .background(Color.white.opacity(0.16), in: .rect(cornerRadius: 12))
                        Button { applyMask() } label: {
                            ZStack {
                                if busy { ProgressView().onPrimaryTint() }
                                else { Text(Strings.apply).font(.system(size: 15, weight: .semibold)).onPrimaryInk() }
                            }
                            .frame(maxWidth: .infinity, minHeight: 48)
                            .primaryBackground(in: .rect(cornerRadius: 12))
                        }
                        .disabled(strokes.isEmpty || busy)
                        .opacity(strokes.isEmpty ? 0.45 : 1)
                        Button(Strings.done) { dismiss() }
                            .font(.system(size: 15, weight: .semibold)).foregroundStyle(.white)
                            .frame(maxWidth: .infinity, minHeight: 48)
                            .background(Color.white.opacity(0.16), in: .rect(cornerRadius: 12))
                    }
                }
                .padding(.horizontal, 20)
                .padding(.bottom, 18)
            }
        }
    }

    private func fittedRect(_ imageSize: CGSize, in bounds: CGSize) -> CGRect {
        let scale = min(bounds.width / max(imageSize.width, 1), bounds.height / max(imageSize.height, 1))
        let w = imageSize.width * scale, h = imageSize.height * scale
        return CGRect(x: (bounds.width - w) / 2, y: (bounds.height - h) / 2, width: w, height: h)
    }

    private func applyMask() {
        guard !strokes.isEmpty, !busy else { return }
        busy = true
        let mw = 240, mh = 320
        var mask = [UInt8](repeating: 0, count: mw * mh)
        for stroke in strokes {
            let rPx = max(stroke.radius * CGFloat(mw), 3), r2 = rPx * rPx
            for k in stroke.points.indices {
                let p0 = stroke.points[k], p1 = k + 1 < stroke.points.count ? stroke.points[k + 1] : p0
                let dist = hypot((p1.x - p0.x) * CGFloat(mw), (p1.y - p0.y) * CGFloat(mh))
                let steps = max(Int(dist / 2), 1)
                for s in 0...steps {
                    let u = CGFloat(s) / CGFloat(steps)
                    let cx = (p0.x + (p1.x - p0.x) * u) * CGFloat(mw)
                    let cy = (p0.y + (p1.y - p0.y) * u) * CGFloat(mh)
                    let x0 = max(Int(cx - rPx), 0), x1 = min(Int(cx + rPx), mw - 1)
                    let y0 = max(Int(cy - rPx), 0), y1 = min(Int(cy + rPx), mh - 1)
                    for y in y0...y1 {
                        for x in x0...x1 {
                            let dx = CGFloat(x) - cx, dy = CGFloat(y) - cy
                            if dx * dx + dy * dy <= r2 { mask[y * mw + x] = 1 }
                        }
                    }
                }
            }
        }
        model.fillMargin(page, mask: mask, width: mw, height: mh) { guarded in
            busy = false
            strokes = []
            guardedShare = guarded
        }
    }
}