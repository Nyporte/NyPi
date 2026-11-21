// Renders the NyPi icon set:
//   swift scripts/make-icon.swift            (from the repository root)
// writes the icon, the bare mark and the loading animation into docs/brand/, and the board's icons into
// crates/nypi-board-ui/static/.
//   swift scripts/make-icon.swift --app <folder>
// writes NyPi.app's AppIcon.icns and its menu-bar icons (template PNGs at 1x and 2x, and the attention
// variant with the spark-coloured dot) into <folder> instead; scripts/build-macos-app.sh uses it.
//
// The mark is an orbit: an orange spark at the centre of a tilted oval ring, open once toward the
// upper-right corner. The ring is a touch heavier in front than behind, as if seen in perspective.
// For loading, the gap travels round the still oval and the spark pulses (`nypi-loading.gif`).
import AppKit

/// Geometry on Apple's 1024 icon grid, in a 160-unit tile space (y down) for readability.
enum Mark {
    static let tile = (x: 100.0, y: 100.0, size: 824.0)
    static let unit = 824.0 / 160.0
    static let tileRadius = 36.0
    static let dotRadius = 9.5
    /// The ring's semi-axes and tilt (degrees; negative lifts its right end), centred on the tile.
    static let (across, deep, tilt) = (54.0, 31.0, -26.0)
    /// The ring's stroke at its front (bottom) and back (top): close, so it stays one line.
    static let (front, back) = (15.5, 12.0)
    /// The screen angle (y down, 0 = right) from the spark to the middle of the gap, and the
    /// centre-to-centre distance from there to each open end, so the gap is even on both sides.
    static let (gapToward, halfGap) = (-60.0, 13.0)

    static func rad(_ d: Double) -> Double { d * .pi / 180 }
    static let centre = CGPoint(x: tile.x + unit * 80, y: tile.y + unit * 80)

    /// A point of the ring's centre line at parameter angle `s` (degrees; before the tilt, 90 is
    /// the front and 270 the back), on the canvas.
    static func at(_ s: Double) -> CGPoint {
        let (x, y) = (across * cos(rad(s)), deep * sin(rad(s)))
        return CGPoint(x: centre.x + unit * (x * cos(rad(tilt)) - y * sin(rad(tilt))),
                       y: centre.y + unit * (x * sin(rad(tilt)) + y * cos(rad(tilt))))
    }

    /// The stroke's width at `s`, in canvas units: heavier toward the front.
    static func width(_ s: Double) -> Double { unit * (back + (front - back) * (1 + sin(rad(s))) / 2) }

    /// The resting ring, as the icon shows it.
    static let still = Ring(gapToward: gapToward)

    static var sparkRadius: Double { dotRadius * unit }
    static var spark: CGPoint { centre }

    /// The glyph's bounds on the canvas.
    static var glyphBounds: CGRect {
        let xs = still.outline.map(\.x), ys = still.outline.map(\.y)
        var box = CGRect(x: xs.min()!, y: ys.min()!, width: xs.max()! - xs.min()!, height: ys.max()! - ys.min()!)
        for (c, r) in still.caps { box = box.union(CGRect(x: c.x - r, y: c.y - r, width: 2 * r, height: 2 * r)) }
        return box
    }

    /// The loading animation: the gap goes round the oval once per `turn` seconds, its speed set
    /// by where it is, as a body on an orbit moves: fastest across the front of the oval, straight
    /// below the spark (`fastestToward`), slowest over the top, next to its resting place. The speed
    /// is 1 + sway·cos(angle from the front), so it changes without a jolt anywhere, the seam of the
    /// loop included, and with `sway` below 1 it never stops. The oval itself never moves.
    static let (turn, framesPerSecond, sway, fastestToward) = (2.6, 50.0, 0.7, 90.0)
    /// The spark fades with the gap's speed: brightest where the gap is slowest, `faintest` where it
    /// is fastest, so it never disappears and stays in step with the ring.
    static let faintest = 0.35

    /// The gap's speed at screen angle `toward`.
    static func speed(_ toward: Double) -> Double { 1 + sway * cos(rad(toward - fastestToward)) }

    /// When (0...1 of a turn) the gap has gone `d` degrees past its resting place, for d = 0...360.
    static let schedule: [Double] = {
        var times = [0.0]
        for d in 0..<360 {
            // Time is distance over speed; ten slices to a degree.
            let slices = (0..<10).map { 1 / speed(gapToward + Double(d) + (Double($0) + 0.5) / 10) / 10 }
            times.append(times.last! + slices.reduce(0, +))
        }
        return times.map { $0 / times.last! }
    }()

    /// Where the gap is at time `x` (0...1 of a turn), as a screen angle.
    static func toward(at x: Double) -> Double {
        var d = 0
        while d < 359 && schedule[d + 1] <= x { d += 1 }
        let within = (x - schedule[d]) / (schedule[d + 1] - schedule[d])
        return gapToward + Double(d) + within
    }

    /// The spark's opacity when the gap is at `toward`.
    static func glow(_ toward: Double) -> Double {
        faintest + (1 - faintest) * (0.5 - 0.5 * cos(rad(toward - fastestToward)))
    }
}

/// The oval ring with its gap at one place. The oval and its weight are fixed to the ring's
/// parameter angle; only where the gap is cut changes.
struct Ring {
    /// The screen angle (y down, 0 = right) from the spark to the middle of the gap.
    let gapToward: Double
    /// The ring runs from one side of the gap (`start`) the long way round to the other (`end`).
    let start: Double, end: Double

    init(gapToward: Double) {
        self.gapToward = gapToward
        let c = Mark.centre
        func miss(_ s: Double) -> Double {
            let p = Mark.at(s)
            return abs(remainder(atan2(p.y - c.y, p.x - c.x) * 180 / .pi - gapToward, 360))
        }
        // The middle of the gap: where the ring meets the line from the spark at `gapToward`.
        var gapAt = 0.0
        for s in stride(from: 0.0, to: 360, by: 1) where miss(s) < miss(gapAt) { gapAt = s }
        for s in stride(from: gapAt - 1, through: gapAt + 1, by: 0.01) where miss(s) < miss(gapAt) { gapAt = s }
        // Each end is where the ring is first `halfGap` from the gap's middle.
        let middle = Mark.at(gapAt)
        func endFrom(step: Double) -> Double {
            var s = gapAt
            while hypot(Mark.at(s).x - middle.x, Mark.at(s).y - middle.y) < Mark.halfGap * Mark.unit { s += step }
            return s
        }
        start = endFrom(step: 0.01)
        end = endFrom(step: -0.01) + 360
    }

    /// The ring's outline: its two edges, offset from the centre line by half the width there.
    var outline: [CGPoint] {
        let steps = 360
        var outer: [CGPoint] = [], inner: [CGPoint] = []
        for i in 0...steps {
            let s = start + (end - start) * Double(i) / Double(steps)
            let (p, q) = (Mark.at(s), Mark.at(s + 0.01))
            let length = hypot(q.x - p.x, q.y - p.y)
            let (nx, ny) = (-(q.y - p.y) / length, (q.x - p.x) / length)
            let w = Mark.width(s) / 2
            outer.append(CGPoint(x: p.x + nx * w, y: p.y + ny * w))
            inner.append(CGPoint(x: p.x - nx * w, y: p.y - ny * w))
        }
        return outer + inner.reversed()
    }

    /// The round ends: centre and radius.
    var caps: [(CGPoint, Double)] { [start, end].map { (Mark.at($0), Mark.width($0) / 2) } }
}

enum Palette {
    static let tileTop = "#3054EB", tileBottom = "#1A33AD"   // cobalt
    static let cream = "#F6EFE3", spark = "#EB7A47"
    static let ink = "#2443CF"                                 // the mark on a light page
    static func rgb(_ hex: String) -> (Double, Double, Double) {
        let v = Int(hex.dropFirst(), radix: 16)!
        return (Double(v >> 16 & 255) / 255, Double(v >> 8 & 255) / 255, Double(v & 255) / 255)
    }
    static func cg(_ hex: String, _ alpha: Double = 1) -> CGColor {
        let (r, g, b) = rgb(hex)
        return CGColor(srgbRed: r, green: g, blue: b, alpha: alpha)
    }
}

// MARK: - SVG

func f(_ v: Double) -> String { String(format: "%.2f", v) }

/// The ring's outline as SVG path data.
var outlineData: String {
    let points = Mark.still.outline.map { String(format: "%.1f %.1f", $0.x, $0.y) }
    return "M" + points.joined(separator: " L") + " Z"
}

/// The ring (outline and round ends) in `fill`, and the spark.
func glyphSVG(fill: String, indent: String) -> String {
    let ring = ["<path d=\"\(outlineData)\" fill=\"\(fill)\"/>"]
        + Mark.still.caps.map { "<circle cx=\"\(f($0.0.x))\" cy=\"\(f($0.0.y))\" r=\"\(f($0.1))\" fill=\"\(fill)\"/>" }
    let spark = "<circle cx=\"\(f(Mark.spark.x))\" cy=\"\(f(Mark.spark.y))\" r=\"\(f(Mark.sparkRadius))\" fill=\"\(Palette.spark)\"/>"
    return (ring + [spark]).joined(separator: "\n" + indent)
}

let tileGradient = """
<linearGradient id="tile" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="\(Palette.tileTop)"/><stop offset="1" stop-color="\(Palette.tileBottom)"/></linearGradient>
    <linearGradient id="sheen" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".16"/><stop offset="1" stop-color="#fff" stop-opacity="0"/></linearGradient>
"""
let tileRect = "x=\"100\" y=\"100\" width=\"824\" height=\"824\" rx=\"\(f(Mark.tileRadius * Mark.unit))\""

/// The app icon: tile on the 1024 grid, with a drop shadow under the tile and a shadow under the mark.
let iconSVG = """
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024">
  <defs>
    \(tileGradient)
    <filter id="drop" x="-20%" y="-20%" width="140%" height="140%"><feDropShadow dx="0" dy="10" stdDeviation="11" flood-color="#000" flood-opacity=".3"/></filter>
    <filter id="lift" x="-30%" y="-30%" width="160%" height="160%"><feDropShadow dx="0" dy="8" stdDeviation="9" flood-color="#08124D" flood-opacity=".4"/></filter>
    <clipPath id="clip"><rect \(tileRect)/></clipPath>
  </defs>
  <rect \(tileRect) fill="url(#tile)" filter="url(#drop)"/>
  <rect x="100" y="100" width="824" height="412" fill="url(#sheen)" clip-path="url(#clip)"/>
  <g filter="url(#lift)">
    \(glyphSVG(fill: Palette.cream, indent: "    "))
  </g>
</svg>

"""

/// The favicon: the tile cropped to its edges, without shadows, which only blur at tab size.
let faviconSVG = """
<svg xmlns="http://www.w3.org/2000/svg" viewBox="100 100 824 824">
  <defs>
    \(tileGradient)
    <clipPath id="clip"><rect \(tileRect)/></clipPath>
  </defs>
  <rect \(tileRect) fill="url(#tile)"/>
  <rect x="100" y="100" width="824" height="412" fill="url(#sheen)" clip-path="url(#clip)"/>
  \(glyphSVG(fill: Palette.cream, indent: "  "))
</svg>

"""

/// The bare mark on a transparent background, for a page header.
func markSVG(color: String) -> String {
    let b = Mark.glyphBounds.insetBy(dx: -8, dy: -8)
    return """
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="\(f(b.minX)) \(f(b.minY)) \(f(b.width)) \(f(b.height))">
      \(glyphSVG(fill: color, indent: "  "))
    </svg>

    """
}

// MARK: - PNG

struct Style {
    var crop = false          // draw only the tile, edge to edge (favicons, web app icons)
    var rounded = true        // false for apple-touch-icon, which iOS rounds itself
    var shadows = true
}

func render(_ pixels: Int, _ style: Style) -> Data {
    NSBitmapImageRep(cgImage: image(pixels, style)).representation(using: .png, properties: [:])!
}

/// The icon as an image, with the ring's gap where `ring` has it.
func image(_ pixels: Int, _ style: Style, ring: Ring = Mark.still, glow: Double = 1) -> CGImage {
    let ctx = CGContext(data: nil, width: pixels, height: pixels, bitsPerComponent: 8, bytesPerRow: 0,
                        space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    // y down, in 1024 grid units (or the 824 tile when cropped).
    let (origin, span) = style.crop ? (100.0, 824.0) : (0.0, 1024.0)
    let k = Double(pixels) / span
    ctx.translateBy(x: 0, y: Double(pixels))
    ctx.scaleBy(x: k, y: -k)
    ctx.translateBy(x: -origin, y: -origin)
    // Shadow offsets and blur are in device pixels, y up.
    func shadow(_ dy: Double, _ blur: Double, _ color: CGColor) {
        ctx.setShadow(offset: CGSize(width: 0, height: -dy * k), blur: blur * k, color: color)
    }

    let rect = CGRect(x: 100, y: 100, width: 824, height: 824)
    let r = style.rounded ? Mark.tileRadius * Mark.unit : 0
    let shape = CGPath(roundedRect: rect, cornerWidth: r, cornerHeight: r, transform: nil)

    if style.shadows && !style.crop {
        ctx.saveGState()
        shadow(10, 22, Palette.cg("#000000", 0.3))
        ctx.addPath(shape); ctx.setFillColor(.black); ctx.fillPath()
        ctx.restoreGState()
    }
    ctx.saveGState()
    ctx.addPath(shape); ctx.clip()
    let colors = [Palette.cg(Palette.tileTop), Palette.cg(Palette.tileBottom)] as CFArray
    ctx.drawLinearGradient(CGGradient(colorsSpace: nil, colors: colors, locations: [0, 1])!,
                           start: CGPoint(x: 0, y: 100), end: CGPoint(x: 0, y: 924), options: [])
    let sheen = [Palette.cg("#FFFFFF", 0.16), Palette.cg("#FFFFFF", 0)] as CFArray
    ctx.drawLinearGradient(CGGradient(colorsSpace: nil, colors: sheen, locations: [0, 1])!,
                           start: CGPoint(x: 0, y: 100), end: CGPoint(x: 0, y: 512), options: [])
    ctx.restoreGState()

    ctx.saveGState()
    if style.shadows { shadow(8, 18, Palette.cg("#08124D", 0.4)) }
    // One layer, so the ring and the spark cast a single shadow.
    ctx.beginTransparencyLayer(auxiliaryInfo: nil)
    // The ends are filled on their own: in one path their winding could cancel the outline's.
    ctx.setFillColor(Palette.cg(Palette.cream))
    let body = CGMutablePath()
    body.addLines(between: ring.outline)
    body.closeSubpath()
    ctx.addPath(body); ctx.fillPath()
    for (c, radius) in ring.caps {
        ctx.fillEllipse(in: CGRect(x: c.x - radius, y: c.y - radius, width: 2 * radius, height: 2 * radius))
    }

    let d = Mark.sparkRadius
    ctx.setFillColor(Palette.cg(Palette.spark, glow))
    ctx.fillEllipse(in: CGRect(x: Mark.spark.x - d, y: Mark.spark.y - d, width: d * 2, height: d * 2))
    ctx.endTransparencyLayer()
    ctx.restoreGState()

    return ctx.makeImage()!
}

/// The loading animation as a looping GIF: the tile cropped to its edges, the gap going round.
func loadingGIF(_ pixels: Int) -> Data {
    let frames = Int(Mark.turn * Mark.framesPerSecond)
    let data = NSMutableData()
    let gif = CGImageDestinationCreateWithData(data, "com.compuserve.gif" as CFString, frames, nil)!
    CGImageDestinationSetProperties(gif, [kCGImagePropertyGIFDictionary: [kCGImagePropertyGIFLoopCount: 0]] as CFDictionary)
    let delay = 1 / Mark.framesPerSecond
    let timing = [kCGImagePropertyGIFDictionary: [kCGImagePropertyGIFDelayTime: delay,
                                                  kCGImagePropertyGIFUnclampedDelayTime: delay]] as CFDictionary
    for i in 0..<frames {
        let toward = Mark.toward(at: Double(i) / Double(frames))
        CGImageDestinationAddImage(gif, image(pixels, Style(crop: true), ring: Ring(gapToward: toward),
                                              glow: Mark.glow(toward)), timing)
    }
    CGImageDestinationFinalize(gif)
    return data as Data
}

// MARK: - The macOS app (decision D103)

/// The attention dot of the menu-bar icon, as fractions of its square (y down), in the ring's
/// gap toward the upper right. NyPi.app draws the dot again in the spark's colour at this place
/// (apps/macos/StatusItem.swift), so the two must agree.
enum Badge {
    static let (x, y, radius, clearance) = (0.82, 0.19, 0.15, 0.23)
}

/// The menu-bar glyph: the ring and the spark in black on transparent, for a template image that
/// macOS tints for a light or a dark menu bar. With `badge`, a gap is cut round the attention dot
/// and the dot is drawn in the spark's colour.
func menuBarIcon(_ pixels: Int, badge: Bool) -> Data {
    let ctx = CGContext(data: nil, width: pixels, height: pixels, bitsPerComponent: 8, bytesPerRow: 0,
                        space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    let size = Double(pixels)
    // y down, with the glyph's bounds fitted into the square.
    let bounds = Mark.glyphBounds
    let k = size * 0.94 / max(bounds.width, bounds.height)
    ctx.translateBy(x: 0, y: size)
    ctx.scaleBy(x: 1, y: -1)
    ctx.saveGState()
    ctx.translateBy(x: (size - bounds.width * k) / 2, y: (size - bounds.height * k) / 2)
    ctx.scaleBy(x: k, y: k)
    ctx.translateBy(x: -bounds.minX, y: -bounds.minY)
    ctx.setFillColor(.black)
    let body = CGMutablePath()
    body.addLines(between: Mark.still.outline)
    body.closeSubpath()
    ctx.addPath(body); ctx.fillPath()
    for (c, radius) in Mark.still.caps {
        ctx.fillEllipse(in: CGRect(x: c.x - radius, y: c.y - radius, width: 2 * radius, height: 2 * radius))
    }
    let d = Mark.sparkRadius * 1.25
    ctx.fillEllipse(in: CGRect(x: Mark.spark.x - d, y: Mark.spark.y - d, width: d * 2, height: d * 2))
    // Back to pixels, y down.
    ctx.restoreGState()
    if badge {
        let (cx, cy) = (Badge.x * size, Badge.y * size)
        let clear = Badge.clearance * size, dot = Badge.radius * size
        ctx.setBlendMode(.clear)
        ctx.fillEllipse(in: CGRect(x: cx - clear, y: cy - clear, width: clear * 2, height: clear * 2))
        ctx.setBlendMode(.normal)
        ctx.setFillColor(Palette.cg(Palette.spark))
        ctx.fillEllipse(in: CGRect(x: cx - dot, y: cy - dot, width: dot * 2, height: dot * 2))
    }
    return NSBitmapImageRep(cgImage: ctx.makeImage()!).representation(using: .png, properties: [:])!
}

/// `swift scripts/make-icon.swift --app <folder>`: NyPi.app's `AppIcon.icns` (through an
/// `.iconset` and `iconutil`) and its menu-bar icons at 1x and 2x, into `folder`.
func writeAppAssets(_ out: URL) throws {
    let files = FileManager.default
    try files.createDirectory(at: out, withIntermediateDirectories: true)
    let iconset = files.temporaryDirectory.appendingPathComponent("NyPi-\(UUID().uuidString).iconset")
    try files.createDirectory(at: iconset, withIntermediateDirectories: true)
    defer { try? files.removeItem(at: iconset) }
    for points in [16, 32, 128, 256, 512] {
        try render(points, Style()).write(to: iconset.appendingPathComponent("icon_\(points)x\(points).png"))
        try render(points * 2, Style()).write(to: iconset.appendingPathComponent("icon_\(points)x\(points)@2x.png"))
    }
    let iconutil = Process()
    iconutil.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
    iconutil.arguments = ["-c", "icns", iconset.path, "-o", out.appendingPathComponent("AppIcon.icns").path]
    try iconutil.run()
    iconutil.waitUntilExit()
    guard iconutil.terminationStatus == 0 else {
        FileHandle.standardError.write(Data("iconutil could not make AppIcon.icns.\n".utf8))
        exit(1)
    }
    // The status item is 18 points square.
    for (name, badge) in [("MenuBarIcon", false), ("MenuBarIconAttention", true)] {
        try menuBarIcon(18, badge: badge).write(to: out.appendingPathComponent("\(name).png"))
        try menuBarIcon(36, badge: badge).write(to: out.appendingPathComponent("\(name)@2x.png"))
    }
}

let arguments = CommandLine.arguments
if let flag = arguments.firstIndex(of: "--app") {
    guard flag + 1 < arguments.count else {
        FileHandle.standardError.write(Data("Usage: swift scripts/make-icon.swift --app <folder>\n".utf8))
        exit(2)
    }
    try writeAppAssets(URL(fileURLWithPath: arguments[flag + 1]))
    exit(0)
}

// MARK: - Output

let root = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
let brand = root.appendingPathComponent("docs/brand")
let board = root.appendingPathComponent("crates/nypi-board-ui/static")
guard FileManager.default.fileExists(atPath: board.path) else {
    FileHandle.standardError.write(Data("Run this from the NyPi repository root.\n".utf8))
    exit(1)
}
try FileManager.default.createDirectory(at: brand, withIntermediateDirectories: true)
func write(_ folder: URL, _ name: String, _ data: Data) throws { try data.write(to: folder.appendingPathComponent(name)) }

try write(brand, "nypi-icon.svg", Data(iconSVG.utf8))
try write(brand, "nypi-mark.svg", Data(markSVG(color: Palette.ink).utf8))
try write(brand, "nypi-mark-light.svg", Data(markSVG(color: Palette.cream).utf8))
for size in [256, 512, 1024] { try write(brand, "nypi-icon-\(size).png", render(size, Style())) }
try write(brand, "nypi-loading.gif", loadingGIF(256))

try write(board, "icon.svg", Data(faviconSVG.utf8))
for size in [192, 512] { try write(board, "icon-\(size).png", render(size, Style(crop: true))) }
try write(board, "apple-touch-icon.png", render(180, Style(crop: true, rounded: false)))
