// usage: sheet out.png columns width in...   Tiles images into one.
import AppKit
let a = CommandLine.arguments, columns = Int(a[2])!, width = CGFloat(Double(a[3])!)
let images = a[4...].map { NSBitmapImageRep(data: try! Data(contentsOf: URL(fileURLWithPath: $0)))! }
let h = width * CGFloat(images[0].pixelsHigh) / CGFloat(images[0].pixelsWide), gap: CGFloat = 10
let rows = (images.count + columns - 1) / columns
let w = Int(CGFloat(columns) * (width + gap)), t = Int(CGFloat(rows) * (h + gap))
let out = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: t, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: out)
NSGraphicsContext.current!.imageInterpolation = .high
for (i, image) in images.enumerated() {
  let x = CGFloat(i % columns) * (width + gap), y = CGFloat(rows - 1 - i / columns) * (h + gap)
  image.draw(in: NSRect(x: x, y: y, width: width, height: h))
}
try! out.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: a[1]))
