import QuartzCore
import SwiftUI

/// A pill's time when it goes on its own: its life, what was left when it last ran or stopped, and
/// since when it's run (nil: held, a finger or VoiceOver on the pill). Times are CACurrentMediaTime's.
struct Countdown: Equatable {
    let life: TimeInterval
    var left: TimeInterval
    var since: CFTimeInterval?

    init(_ life: TimeInterval) {
        self.life = life
        left = life
        since = CACurrentMediaTime()
    }

    var held: Bool { since == nil }

    func remaining(_ now: CFTimeInterval = CACurrentMediaTime()) -> TimeInterval {
        since.map { max(left - (now - $0), 0) } ?? left
    }

    mutating func hold(_ on: Bool, _ now: CFTimeInterval = CACurrentMediaTime()) {
        if on, since != nil {
            left = remaining(now)
            since = nil
        } else if !on, since == nil {
            since = now
        }
    }
}

/// A pill's time left when it goes on its own (DESIGN.md: a thin line along its foot, draining
/// linearly): the accent, from its end, each frame while it runs, still while it's `paused` (a finger
/// or VoiceOver on the pill). An overlay at the pill's foot; none under Reduce Motion.
struct Drain: View {
    let life: TimeInterval
    let paused: Bool
    /// The time left, now.
    let left: () -> TimeInterval

    var body: some View {
        TimelineView(.animation(minimumInterval: nil, paused: paused)) { _ in
            let share = left() / life
            GeometryReader { g in
                Capsule().fill(Color(.accent)).frame(width: g.size.width * share, height: 2)
            }
        }
        .frame(height: 2)
        .padding(.horizontal, 20)
        .padding(.bottom, 4)
        .accessibilityHidden(true)
    }
}
