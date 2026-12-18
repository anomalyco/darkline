const doc = event.document ? event.document : null;
const pages = doc ? doc.pages : 0;
const page = doc ? doc.page : 0;
const width = doc ? doc.width : 0;
const height = doc ? doc.height : 0;
if (doc && event.action === "quote-selection" && doc.selection) {
  return {
    controls: [{ kind: "label", text: "Markdown excerpt" }],
    output: "> " + doc.selection + " — " + doc.title + ", p. " + page
  };
}
if (doc && event.action === "export-summary") {
  return {
    controls: [{ kind: "label", text: "Document summary" }],
    output: doc.title + " — " + pages + " pages; page " + page + ": " + width + " × " + height + " pt"
  };
}
if (doc && event.action === "show-page-size") {
  return { controls: [{ kind: "label", text: "Page " + page + ": " + width + " × " + height + " pt" }] };
}
return {
  controls: [
    { kind: "label", text: "Document" },
    { kind: "label", text: doc ? (pages === 1 ? "1 page" : pages + " pages") : "No document open" },
    { kind: "label", text: doc ? "Page " + page + " of " + pages : "Page: none" },
    { kind: "label", text: doc ? "Size " + width + " × " + height + " pt" : "Size: none" }
  ]
};
