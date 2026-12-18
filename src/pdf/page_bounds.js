// mutool pages omits inherited page attributes. Use the renderer's bounds so
// the reader sees the same crop, rotation and scaling as mutool draw.
var pdf = new PDFDocument(scriptArgs[0]);
if (pdf.needsPassword()) {
    throw new Error("PDF requires a password");
}

function pageBounds(index) {
    // MuPDF supplies a default sheet for empty boxes. Reject these before
    // publishing a staged download, even if only a later page is damaged.
    var page = pdf.findPage(index);
    var media = page.getInheritable("MediaBox");
    var crop = page.getInheritable("CropBox");
    if (invalidBox(media) || (crop && invalidBox(crop))) {
        throw new Error("Invalid PDF page box");
    }

    return pdf.loadPage(index).getBounds();
}

function invalidBox(box) {
    if (!box || !box.isArray() || box.length !== 4) {
        return true;
    }

    for (var i = 0; i < box.length; i++) {
        if (!box[i] || !box[i].isNumber()) {
            return true;
        }
    }

    return box[0].asNumber() === box[2].asNumber() ||
        box[1].asNumber() === box[3].asNumber();
}

var bounds = [];
var count = pdf.countPages();
if (scriptArgs.length > 1 && count > Number(scriptArgs[1])) {
    throw new Error("PDF exceeds the discovery page limit");
}

for (var index = 0; index < count; index++) {
    bounds.push(pageBounds(index));
}

print(JSON.stringify(bounds));
