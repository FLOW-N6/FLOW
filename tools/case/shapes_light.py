#!/usr/bin/env python3
"""Generates crates/flown6-export/case/shapes-light.json from the vendored CASE/UCO shapes.

The file is the basis of the built-in structure check (`validate_case_light` in Rust):
direct superclasses of all classes, all defined properties and – for the classes the
exporter produces, including superclasses – the SHACL property shapes (datatype, class, nodeKind,
minCount, maxCount, in) with severity Violation. The full SHACL check is done by pyshacl
(tools/case-validate.sh); this file does not replace it.

Usage (needs rdflib >= 7, e.g. from the venv of tools/case-validate.sh):
    python3 tools/case/shapes_light.py
"""

import json
import pathlib
import sys

import rdflib
from rdflib.namespace import OWL, RDF, RDFS, SH, XSD

ROOT = pathlib.Path(__file__).resolve().parents[2]
CRATE = ROOT / "crates" / "flown6-export" / "case"
SHAPES = CRATE / "shapes"
OUT = CRATE / "shapes-light.json"

# Classes the exporter produces independently of the mapping.
STRUCTURAL = [
    "uco-core:Bundle", "uco-tool:Tool", "uco-core:Relationship", "uco-observable:ObservableRelationship", "uco-observable:File",
    "uco-observable:FileFacet", "uco-observable:ContentData", "uco-observable:ContentDataFacet",
    "uco-types:Hash", "case-investigation:ProvenanceRecord", "case-investigation:InvestigativeAction",
    "uco-core:ExternalReference", "uco-observable:ObservableObject",
]


def curie(iri):
    s = str(iri)
    for base, pfx in (("https://ontology.unifiedcyberontology.org/uco/", "uco-"), ("https://ontology.caseontology.org/case/", "case-")):
        if s.startswith(base):
            rest = s[len(base):]
            if "/" in rest:
                ns, local = rest.split("/", 1)
                return f"{pfx}{ns}:{local}"
    if s.startswith(str(XSD)):
        return "xsd:" + s[len(str(XSD)):]
    if s.startswith(str(SH)):
        return "sh:" + s[len(str(SH)):]
    if s.startswith(str(OWL)):
        return "owl:" + s[len(str(OWL)):]
    return s


def main():
    g = rdflib.Graph()
    for ttl in sorted(SHAPES.rglob("*.ttl")):
        g.parse(ttl, format="turtle")
    mapping = json.loads((CRATE / "mapping.json").read_text(encoding="utf-8"))

    classes = {}
    for c in sorted(set(g.subjects(RDF.type, OWL.Class)), key=str):
        if isinstance(c, rdflib.BNode):
            continue
        classes[curie(c)] = sorted(curie(s) for s in g.objects(c, RDFS.subClassOf) if not isinstance(s, rdflib.BNode))
    props = sorted({curie(p) for t in (OWL.ObjectProperty, OWL.DatatypeProperty, RDF.Property) for p in g.subjects(RDF.type, t) if not isinstance(p, rdflib.BNode)})

    wanted = set(STRUCTURAL) | {mapping["fallback_class"]} | set(mapping["class_aliases"].values())
    for extra in mapping.get("extra_types", {}).values():
        wanted |= set(extra)
    for o in mapping["objects"].values():
        wanted |= {o["class"], o["facet"]}

    def walk(specs):
        for p in specs:
            if p["kind"] == "inline":
                wanted.add(p["type"])
                walk(p["properties"])

    for cls, spec in mapping["classes"].items():
        wanted.add(cls)
        for f in spec["facets"]:
            wanted.add(f["type"])
            walk(f["properties"])
    missing = sorted(c for c in wanted if c not in classes)
    if missing:
        sys.exit(f"Classes in the mapping are missing from the shapes: {missing}")
    # Add superclasses.
    todo = list(wanted)
    while todo:
        c = todo.pop()
        for s in classes.get(c, []):
            if s not in wanted and s in classes:
                wanted.add(s)
                todo.append(s)

    def iri(c):
        pfx, local = c.split(":", 1)
        if pfx.startswith("uco-"):
            return rdflib.URIRef(f"https://ontology.unifiedcyberontology.org/uco/{pfx[4:]}/{local}")
        if pfx.startswith("case-"):
            return rdflib.URIRef(f"https://ontology.caseontology.org/case/{pfx[5:]}/{local}")
        if pfx == "owl":
            return OWL[local]
        raise ValueError(c)

    shapes = {}
    for c in sorted(wanted):
        if c.startswith("owl:"):
            continue
        out = []
        for ps in g.objects(iri(c), SH.property):
            sev = g.value(ps, SH.severity)
            if sev is not None and sev != SH.Violation:
                continue
            path = g.value(ps, SH.path)
            if path is None or isinstance(path, rdflib.BNode):
                continue
            e = {"path": curie(path)}
            for key, pred in (("datatype", SH.datatype), ("class", SH["class"]), ("node_kind", SH.nodeKind)):
                v = g.value(ps, pred)
                if v is not None:
                    e[key] = curie(v)
            for key, pred in (("min", SH.minCount), ("max", SH.maxCount)):
                v = g.value(ps, pred)
                if v is not None:
                    e[key] = int(v)
            lst = g.value(ps, SH["in"])
            if lst is not None:
                e["in"] = [str(x) for x in rdflib.collection.Collection(g, lst)]
            if len(e) > 1:
                out.append(e)
        out.sort(key=lambda e: json.dumps(e, sort_keys=True))
        shapes[c] = out

    doc = {
        "comment": "Generated by tools/case/shapes_light.py from case/shapes/ – do not edit by hand.",
        "case_version": mapping["case_version"],
        "uco_version": mapping["uco_version"],
        "classes": classes,
        "properties": props,
        "shapes": shapes,
    }
    OUT.write_text(json.dumps(doc, indent=1, ensure_ascii=False, sort_keys=True) + "\n", encoding="utf-8")
    print(f"{OUT}: {len(classes)} classes, {len(props)} properties, {len(shapes)} shapes")


if __name__ == "__main__":
    main()
