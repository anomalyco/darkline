const doc = event.document ? event.document : null;
const pages = doc ? doc.pages : 0;
const page = doc ? doc.page : 0;
const width = doc ? doc.width : 0;
const height = doc ? doc.height : 0;
return {
  controls: [
    { kind: "label", text: "Document" },
    { kind: "label", text: doc ? (pages === 1 ? "1 page" : pages + " pages") : "No document open" },
    { kind: "label", text: doc ? "Page " + page + " of " + pages : "Page: none" },
    { kind: "label", text: doc ? "Size " + width + " × " + height + " pt" : "Size: none" }
  ]
};
