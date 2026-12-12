// Renders the NyPi icon set:
//   swift scripts/make-icon.swift            (from the repository root)
// writes the icon and the bare mark into docs/brand/, and the board's icons into
// crates/nypi-board-ui/static/.
//   swift scripts/make-icon.swift --app <folder>
// writes NyPi.app's AppIcon.icns and its menu-bar icons (template PNGs at 1x and 2x, and the attention
// variant with the spark-coloured dot) into <folder> instead; scripts/build-macos-app.sh uses it.
//
// The mark (G4 · Lucia Beacon) is a softly bowed rounded-diamond frame open on its northeast edge,
// cradling the warm orange spark at its centre: one flat cream cushion contour and one orange spark,
// on the cobalt tile.
import AppKit

/// Geometry on Apple's 1024 icon grid, in a 160-unit tile space (y down) for readability.
enum Mark {
    static let tile = (x: 100.0, y: 100.0, size: 824.0)
    static let unit = 824.0 / 160.0
    static let tileRadius = 36.0

    // G4 exact proportions (P3 +2.1 watch-cushion bow, P6 streamlined cut, +23% airy golden scale)
    static let scale = 1.23
    static let strokeScale = 1.17
    static let sparkBoost = 1.03

    static let sOut = 36.8 * scale
    static let thickness = 14.6 * strokeScale
    static let sIn = sOut - thickness
    static let crOut = 21.2 * scale
    static let crIn = max(4.0, crOut - 11.0 * strokeScale)
    static let gap = 8.0 * scale
    static let bow = 2.1 * scale
    static let sparkUnits = 10.3 * scale * sparkBoost

    static let centre = CGPoint(x: tile.x + tile.size / 2, y: tile.y + tile.size / 2)

    /// Sampled closed contour points of the cushion-bowed open diamond in 1024 canvas coordinates (y down).
    static let framePoints: [CGPoint] = {
        let g = gap / 2
        let rCutOut = min(thickness * (8.2 / 14.6), max(1.0, sOut - crOut - g))
        let rCutIn = min(thickness - rCutOut - 0.02, max(1.0, sIn - crIn - g))

        var base: [CGPoint] = []
        func addLine(from a: CGPoint, to b: CGPoint) {
            let d = hypot(b.x - a.x, b.y - a.y)
            guard d > 1e-5 else { return }
            let n = max(3, Int(ceil(d / 2.2)))
            for i in 1...n {
                let t = Double(i) / Double(n)
                base.append(CGPoint(x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t))
            }
        }
        func addArc(center c: CGPoint, radius r: Double, start a0: Double, end a1: Double) {
            let span = abs(a1 - a0)
            let n = max(8, Int(ceil(span * r / 2.2)))
            for i in 1...n {
                let t = Double(i) / Double(n)
                let a = a0 + (a1 - a0) * t
                base.append(CGPoint(x: c.x + r * cos(a), y: c.y + r * sin(a)))
            }
        }

        let yMeet = -sOut + rCutOut
        base.append(CGPoint(x: g, y: yMeet))

        // Outer boundary clockwise around the 4 sides + cut outer fillets
        addArc(center: CGPoint(x: g + rCutOut, y: -sOut + rCutOut), radius: rCutOut, start: -.pi, end: -.pi / 2)
        addLine(from: CGPoint(x: g + rCutOut, y: -sOut), to: CGPoint(x: sOut - crOut, y: -sOut))
        addArc(center: CGPoint(x: sOut - crOut, y: -sOut + crOut), radius: crOut, start: -.pi / 2, end: 0)
        addLine(from: CGPoint(x: sOut, y: -sOut + crOut), to: CGPoint(x: sOut, y: sOut - crOut))
        addArc(center: CGPoint(x: sOut - crOut, y: sOut - crOut), radius: crOut, start: 0, end: .pi / 2)
        addLine(from: CGPoint(x: sOut - crOut, y: sOut), to: CGPoint(x: -sOut + crOut, y: sOut))
        addArc(center: CGPoint(x: -sOut + crOut, y: sOut - crOut), radius: crOut, start: .pi / 2, end: .pi)
        addLine(from: CGPoint(x: -sOut, y: sOut - crOut), to: CGPoint(x: -sOut, y: -sOut + crOut))
        addArc(center: CGPoint(x: -sOut + crOut, y: -sOut + crOut), radius: crOut, start: .pi, end: 1.5 * .pi)
        addLine(from: CGPoint(x: -sOut + crOut, y: -sOut), to: CGPoint(x: -g - rCutOut, y: -sOut))

        // Left cut face (outer -> inner)
        addArc(center: CGPoint(x: -g - rCutOut, y: -sOut + rCutOut), radius: rCutOut, start: -.pi / 2, end: 0)
        addLine(from: CGPoint(x: -g, y: -sOut + rCutOut), to: CGPoint(x: -g, y: -sIn - rCutIn))
        addArc(center: CGPoint(x: -g - rCutIn, y: -sIn - rCutIn), radius: rCutIn, start: 0, end: .pi / 2)

        // Inner boundary counter-clockwise around the 4 sides
        addLine(from: CGPoint(x: -g - rCutIn, y: -sIn), to: CGPoint(x: -sIn + crIn, y: -sIn))
        addArc(center: CGPoint(x: -sIn + crIn, y: -sIn + crIn), radius: crIn, start: 1.5 * .pi, end: .pi)
        addLine(from: CGPoint(x: -sIn, y: -sIn + crIn), to: CGPoint(x: -sIn, y: sIn - crIn))
        addArc(center: CGPoint(x: -sIn + crIn, y: sIn - crIn), radius: crIn, start: .pi, end: .pi / 2)
        addLine(from: CGPoint(x: -sIn + crIn, y: sIn), to: CGPoint(x: sIn - crIn, y: sIn))
        addArc(center: CGPoint(x: sIn - crIn, y: sIn - crIn), radius: crIn, start: .pi / 2, end: 0)
        addLine(from: CGPoint(x: sIn, y: sIn - crIn), to: CGPoint(x: sIn, y: -sIn + crIn))
        addArc(center: CGPoint(x: sIn - crIn, y: -sIn + crIn), radius: crIn, start: 0, end: -.pi / 2)
        addLine(from: CGPoint(x: sIn - crIn, y: -sIn), to: CGPoint(x: g + rCutIn, y: -sIn))

        // Right cut face (inner -> start)
        addArc(center: CGPoint(x: g + rCutIn, y: -sIn - rCutIn), radius: rCutIn, start: .pi / 2, end: .pi)
        addLine(from: CGPoint(x: g, y: -sIn - rCutIn), to: CGPoint(x: g, y: yMeet))

        // Apply symmetric watch-cushion entasis `r' = r + bow * cos^2(2*theta)` and rotate +45° into canvas coordinates.
        let c45 = cos(Double.pi / 4), s45 = sin(Double.pi / 4)
        return base.map { pt in
            let r = hypot(pt.x, pt.y)
            let warped: CGPoint
            if r > 1e-5 {
                let c2 = cos(2 * atan2(pt.y, pt.x))
                let s = (r + bow * c2 * c2) / r
                warped = CGPoint(x: pt.x * s, y: pt.y * s)
            } else {
                warped = pt
            }
            let rx = warped.x * c45 - warped.y * s45
            let ry = warped.x * s45 + warped.y * c45
            return CGPoint(x: centre.x + rx * unit, y: centre.y + ry * unit)
        }
    }()

    /// The open cushion-diamond frame path on the 1024 canvas.
    static var glyph: CGPath {
        let p = CGMutablePath()
        for (i, pt) in framePoints.enumerated() {
            if i == 0 { p.move(to: pt) } else { p.addLine(to: pt) }
        }
        p.closeSubpath()
        return p
    }

    static var sparkRadius: Double { sparkUnits * unit }
    static var spark: CGPoint { centre }

    /// The glyph's bounds on the 1024 canvas.
    static var glyphBounds: CGRect { glyph.boundingBoxOfPath }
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

func f(_ v: Double) -> String { String(format: "%.1f", v) }

/// The filled cushion-diamond frame in `color`, and the central orange spark.
func glyphSVG(color: String, indent: String) -> String {
    var cmds: [String] = []
    cmds.reserveCapacity(Mark.framePoints.count + 1)
    for (i, pt) in Mark.framePoints.enumerated() {
        cmds.append("\(i == 0 ? "M" : "L")\(f(pt.x)) \(f(pt.y))")
    }
    cmds.append("Z")
    let frame = "<path d=\"\(cmds.joined(separator: " "))\" fill=\"\(color)\"/>"
    let spark = "<circle cx=\"\(f(Mark.spark.x))\" cy=\"\(f(Mark.spark.y))\" r=\"\(f(Mark.sparkRadius))\" fill=\"\(Palette.spark)\"/>"
    return [frame, spark].joined(separator: "\n" + indent)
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
    \(glyphSVG(color: Palette.cream, indent: "    "))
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
  \(glyphSVG(color: Palette.cream, indent: "  "))
</svg>

"""

/// The bare mark on a transparent background, for a page header.
func markSVG(color: String) -> String {
    let b = Mark.glyphBounds.insetBy(dx: -8, dy: -8)
    return """
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="\(f(b.minX)) \(f(b.minY)) \(f(b.width)) \(f(b.height))">
      \(glyphSVG(color: color, indent: "  "))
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

/// The icon as an image.
func image(_ pixels: Int, _ style: Style) -> CGImage {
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
    // One layer, so the frame and the spark cast a single shadow.
    ctx.beginTransparencyLayer(auxiliaryInfo: nil)
    ctx.addPath(Mark.glyph)
    ctx.setFillColor(Palette.cg(Palette.cream))
    ctx.fillPath()

    let d = Mark.sparkRadius
    ctx.setFillColor(Palette.cg(Palette.spark))
    ctx.fillEllipse(in: CGRect(x: Mark.spark.x - d, y: Mark.spark.y - d, width: d * 2, height: d * 2))
    ctx.endTransparencyLayer()
    ctx.restoreGState()

    return ctx.makeImage()!
}

// MARK: - The macOS app (decision D103)

/// The attention dot of the menu-bar icon, as fractions of its square (y down): it lights up
/// the central spark itself in the spark's colour while the surrounding frame stays monochrome.
/// `MenuBarIconAttention` leaves the centre transparent so `apps/macos/StatusItem.swift` tints
/// only the outer frame and paints the orange spark cleanly with no fringe; both must agree.
enum Badge {
    static let (x, y, radius) = (0.5, 0.5, 0.125)
}

/// The menu-bar glyph: the open cushion-diamond frame and spark in black on transparent, for a
/// template image that macOS tints for a light or a dark menu bar. With `badge`, the centre spark
/// is left transparent for `StatusItem.swift` to paint in the spark's colour.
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
    ctx.addPath(Mark.glyph)
    ctx.setFillColor(.black)
    ctx.fillPath()
    ctx.restoreGState()
    if !badge {
        let (cx, cy) = (Badge.x * size, Badge.y * size)
        let dot = Badge.radius * size
        ctx.setFillColor(.black)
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

try write(board, "icon.svg", Data(faviconSVG.utf8))
for size in [192, 512] { try write(board, "icon-\(size).png", render(size, Style(crop: true))) }
try write(board, "apple-touch-icon.png", render(180, Style(crop: true, rounded: false)))
