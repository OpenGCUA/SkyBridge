import AppKit
import CoreGraphics
import Foundation

guard CommandLine.arguments.count >= 2 else {
    fputs("Usage: generate_icon.swift <output_dir.iconset>\n", stderr)
    exit(1)
}

let iconsetDir = URL(fileURLWithPath: CommandLine.arguments[1])
try FileManager.default.createDirectory(at: iconsetDir, withIntermediateDirectories: true)

func renderIcon(px: Int) -> Data? {
    let size = CGFloat(px)
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    guard let ctx = CGContext(
        data: nil,
        width: px,
        height: px,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: colorSpace,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else { return nil }

    ctx.setAllowsAntialiasing(true)
    ctx.setShouldAntialias(true)
    ctx.interpolationQuality = .high

    // macOS HIG icon safe inset (~9.8% margin, continuous squircle corner radius ~22.5%)
    let inset = size * 0.098
    let box = CGRect(x: inset, y: inset, width: size - 2 * inset, height: size - 2 * inset)
    let radius = box.width * 0.225
    let squircle = CGPath(roundedRect: box, cornerWidth: radius, cornerHeight: radius, transform: nil)

    // Subtle macOS icon drop shadow
    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -size * 0.018),
        blur: size * 0.04,
        color: CGColor(red: 0, green: 0, blue: 0, alpha: 0.34)
    )
    ctx.addPath(squircle)
    ctx.setFillColor(CGColor(red: 0.149, green: 0.169, blue: 0.208, alpha: 1.0))
    ctx.fillPath()
    ctx.restoreGState()

    // Clip to squircle and paint sleek dark slate gradient (#2A313E -> #1D222C -> #141820)
    ctx.saveGState()
    ctx.addPath(squircle)
    ctx.clip()

    let gradColors = [
        CGColor(red: 0.175, green: 0.202, blue: 0.252, alpha: 1.0),
        CGColor(red: 0.149, green: 0.169, blue: 0.208, alpha: 1.0),
        CGColor(red: 0.094, green: 0.110, blue: 0.145, alpha: 1.0),
    ] as CFArray
    if let grad = CGGradient(colorsSpace: colorSpace, colors: gradColors, locations: [0.0, 0.50, 1.0]) {
        ctx.drawLinearGradient(
            grad,
            start: CGPoint(x: box.midX, y: box.maxY),
            end: CGPoint(x: box.midX, y: box.minY),
            options: []
        )
    }

    // Subtle top ambient sky-blue glow
    let sheenColors = [
        CGColor(red: 0.722, green: 0.859, blue: 0.996, alpha: 0.16),
        CGColor(red: 0.722, green: 0.859, blue: 0.996, alpha: 0.0),
    ] as CFArray
    if let sheen = CGGradient(colorsSpace: colorSpace, colors: sheenColors, locations: [0.0, 1.0]) {
        ctx.drawRadialGradient(
            sheen,
            startCenter: CGPoint(x: box.midX, y: box.maxY * 0.92),
            startRadius: 0,
            endCenter: CGPoint(x: box.midX, y: box.maxY * 0.75),
            endRadius: box.width * 0.68,
            options: []
        )
    }

    // Crisp inner rim highlight
    ctx.addPath(squircle)
    ctx.setStrokeColor(CGColor(red: 0.722, green: 0.859, blue: 0.996, alpha: 0.22))
    ctx.setLineWidth(max(1.0, size * 0.012))
    ctx.strokePath()

    // Draw exact SkyBridge suspension-bridge mark (mapped from 128x96 SVG into centered box)
    // Note: CoreGraphics Y axis points UP, so SVG y -> box.maxY - ...
    let svgW: CGFloat = 128.0
    let svgH: CGFloat = 96.0
    let drawW = box.width * 0.84
    let scale = drawW / svgW
    let drawH = svgH * scale
    let ox = box.midX - drawW / 2.0
    let oyTop = box.midY + drawH / 2.0

    func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint {
        CGPoint(x: ox + x * scale, y: oyTop - y * scale)
    }

    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -size * 0.008),
        blur: size * 0.03,
        color: CGColor(red: 0.35, green: 0.65, blue: 1.0, alpha: 0.28)
    )
    // Exact ice-sky-blue #B8DBFE
    ctx.setStrokeColor(CGColor(red: 0.722, green: 0.859, blue: 0.996, alpha: 1.0))
    ctx.setLineWidth(max(1.3, 5.5 * scale))
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)

    // Main catenary & outer side cables
    ctx.beginPath()
    ctx.move(to: pt(18.5, 33.5))
    ctx.addQuadCurve(to: pt(27.0, 18.0), control: pt(23.5, 27.0))
    ctx.addQuadCurve(to: pt(101.0, 18.0), control: pt(64.0, 70.0))
    ctx.addQuadCurve(to: pt(109.5, 33.5), control: pt(104.5, 27.0))
    ctx.strokePath()

    // Left and right towers
    ctx.beginPath()
    ctx.move(to: pt(27.0, 18.0))
    ctx.addLine(to: pt(27.0, 80.5))
    ctx.move(to: pt(101.0, 18.0))
    ctx.addLine(to: pt(101.0, 80.5))
    ctx.strokePath()

    // Four vertical suspender cables
    let suspenders: [(CGFloat, CGFloat)] = [
        (44.0, 36.4),
        (57.3, 43.15),
        (70.7, 43.15),
        (84.0, 36.4),
    ]
    ctx.beginPath()
    for (sx, sy) in suspenders {
        ctx.move(to: pt(sx, sy))
        ctx.addLine(to: pt(sx, 65.0))
    }
    ctx.strokePath()

    // Bridge deck & tower feet
    ctx.beginPath()
    ctx.move(to: pt(17.5, 65.0))
    ctx.addLine(to: pt(110.5, 65.0))
    ctx.move(to: pt(17.5, 80.5))
    ctx.addLine(to: pt(36.5, 80.5))
    ctx.move(to: pt(91.5, 80.5))
    ctx.addLine(to: pt(110.5, 80.5))
    ctx.strokePath()

    ctx.restoreGState()
    ctx.restoreGState()

    guard let cgImage = ctx.makeImage() else { return nil }
    let rep = NSBitmapImageRep(cgImage: cgImage)
    return rep.representation(using: .png, properties: [:])
}

let specs: [(String, Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]

for (name, px) in specs {
    guard let png = renderIcon(px: px) else {
        fputs("Failed rendering \(name)\n", stderr)
        exit(2)
    }
    try png.write(to: iconsetDir.appendingPathComponent(name))
}
print("Generated iconset at \(iconsetDir.path)")
