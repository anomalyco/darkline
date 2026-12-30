import SwiftUI

extension View {
    /// A sheet can scroll without a bar for the system edge effect to attach to.
    func scrollEdgeFade(_ axis: Axis = .vertical) -> some View {
        modifier(ScrollEdgeFade(axis: axis))
    }
}

private struct ScrollEdgeFade: ViewModifier {
    let axis: Axis
    @State private var edges: Edge.Set = []

    func body(content: Content) -> some View {
        let horizontal = axis == .horizontal
        content
            .onScrollGeometryChange(for: Edge.Set.self) { geometry in
                let offset = horizontal ? geometry.contentOffset.x : geometry.contentOffset.y
                let start = horizontal ? geometry.contentInsets.leading : geometry.contentInsets.top
                let end = horizontal ? geometry.contentInsets.trailing : geometry.contentInsets.bottom
                let length = horizontal ? geometry.contentSize.width : geometry.contentSize.height
                let viewport = horizontal ? geometry.containerSize.width : geometry.containerSize.height
                var hidden: Edge.Set = []
                if offset + start > 0.5 { hidden.insert(horizontal ? .leading : .top) }
                if length + end - viewport - offset > 0.5 { hidden.insert(horizontal ? .trailing : .bottom) }
                return hidden
            } action: { _, hidden in edges = hidden }
            .mask {
                if horizontal {
                    HStack(spacing: 0) {
                        if edges.contains(.leading) {
                            LinearGradient(colors: [.clear, .black], startPoint: .leading, endPoint: .trailing).frame(width: 16)
                        }
                        Color.black
                        if edges.contains(.trailing) {
                            LinearGradient(colors: [.black, .clear], startPoint: .leading, endPoint: .trailing).frame(width: 16)
                        }
                    }
                } else {
                    VStack(spacing: 0) {
                        if edges.contains(.top) {
                            LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: .bottom).frame(height: 16)
                        }
                        Color.black
                        if edges.contains(.bottom) {
                            LinearGradient(colors: [.black, .clear], startPoint: .top, endPoint: .bottom).frame(height: 16)
                        }
                    }
                }
            }
    }
}
