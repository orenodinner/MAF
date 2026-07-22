from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from pathlib import Path
from typing import Any


REFERENCE_VIEWPORT = (390, 844)
DEFAULT_ZOOM_MULTIPLIER = 3.2
GRID_ZOOM_MULTIPLIER = 2.0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Run comic_readingNum inference and export MAF reading-route guides."
    )
    parser.add_argument("--engine-root", required=True)
    parser.add_argument("--input-dir", required=True)
    parser.add_argument("--work-dir", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--units-dir", help="Use existing units JSON and skip ML inference (test/debug).")
    parser.add_argument(
        "--speech-text",
        choices=("heuristic", "auto", "none"),
        default="auto",
        help="Dialogue detector. auto is required by production_inference_v1.",
    )
    parser.add_argument("--batch-size", type=int, default=1)
    args = parser.parse_args()

    engine_root = Path(args.engine_root).resolve()
    input_dir = Path(args.input_dir).resolve()
    work_dir = Path(args.work_dir).resolve()
    output_path = Path(args.output).resolve()
    configure_engine_imports(engine_root)

    started = time.perf_counter()
    units_dir = Path(args.units_dir).resolve() if args.units_dir else run_inference(
        engine_root, input_dir, work_dir, args.speech_text, max(1, args.batch_size)
    )
    grid_routes_dir = run_grid_inference(
        engine_root, input_dir, units_dir, work_dir, max(1, args.batch_size)
    )
    bundle = export_bundle(engine_root, units_dir, grid_routes_dir)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(
        json.dumps(bundle, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(f"MAF reading routes: {output_path}")
    print(f"MAF route total seconds: {time.perf_counter() - started:.3f}")
    return 0


def configure_engine_imports(engine_root: Path) -> None:
    required = [
        engine_root / "tools" / "infer_mask2former_instance_order_poc.py",
        engine_root / "tools" / "infer_grid_route_ranker_batch.py",
        engine_root / "src" / "manga_reading_engine" / "reading_route.py",
        engine_root / "models" / "trained" / "full_page_binary_v2" / "best.pt",
        engine_root / "models" / "trained" / "row34_boundary_heatmap_v3" / "best.pt",
        engine_root / "models" / "trained" / "row34_safe_recovery_v4.joblib",
    ]
    missing = [str(path) for path in required if not path.is_file()]
    if missing:
        raise FileNotFoundError("comic_readingNum is incomplete: " + ", ".join(missing))
    for path in (engine_root / "src", engine_root / "tools"):
        if str(path) not in sys.path:
            sys.path.insert(0, str(path))


def run_inference(
    engine_root: Path,
    input_dir: Path,
    work_dir: Path,
    speech_text: str,
    batch_size: int,
) -> Path:
    output_dir = work_dir / "inference"
    command = [
        sys.executable,
        "-u",
        str(engine_root / "tools" / "infer_mask2former_instance_order_poc.py"),
        "--input", str(input_dir),
        "--model-dir", str(engine_root / "models" / "trained" / "mask2former_integrated_v1"),
        "--order-model", str(engine_root / "models" / "trained" / "reading_order_integrated_v1.json"),
        "--output-dir", str(output_dir),
        "--device", "0",
        "--threshold", "0.45",
        "--mask-threshold", "0.50",
        "--nms-iou", "0.55",
        "--min-area-ratio", "0.006",
        "--batch-size", str(batch_size),
        "--amp", "none",
        "--units-only",
        "--speech-text", speech_text,
        "--count-prior-model", str(engine_root / "models" / "trained" / "panel_count_integrated_v1" / "best.pt"),
        "--count-prior-pool-threshold", "0.20",
        "--count-prior-confidence", "0.80",
        "--count-prior-max-delta", "1",
        "--candidate-action-model", str(engine_root / "models" / "trained" / "candidate_action_integrated_v1.joblib"),
        "--candidate-action-yolo", str(engine_root / "models" / "trained" / "combined_onepage_frame_v3" / "best.pt"),
    ]
    subprocess.run(command, cwd=engine_root, check=True)
    return output_dir / "units"


def run_grid_inference(
    engine_root: Path, input_dir: Path, units_dir: Path, work_dir: Path, batch_size: int
) -> Path:
    output_dir = work_dir / "grid_routes"
    command = [
        sys.executable, "-u",
        str(engine_root / "tools" / "infer_grid_route_ranker_batch.py"),
        "--input-dir", str(input_dir), "--units-dir", str(units_dir),
        "--output-dir", str(output_dir), "--batch-size", str(max(1, batch_size)),
    ]
    subprocess.run(command, cwd=engine_root, check=True)
    return output_dir


def export_bundle(engine_root: Path, units_dir: Path, grid_routes_dir: Path) -> dict[str, Any]:

    units_paths = sorted(units_dir.glob("*.units.json"), key=lambda path: path.name.lower())
    if not units_paths:
        raise RuntimeError(f"No units JSON was generated: {units_dir}")

    pages = []
    for page_index, units_path in enumerate(units_paths):
        units_page = json.loads(units_path.read_text(encoding="utf-8"))
        units_page["page_index"] = page_index
        stem = units_path.name[: -len(".units.json")]
        grid_path = grid_routes_dir / f"{stem}.grid-route.json"
        if not grid_path.is_file():
            raise RuntimeError(f"Grid route was not generated: {grid_path}")
        grid_route = json.loads(grid_path.read_text(encoding="utf-8"))
        pages.append({"page_index": page_index, "guide": grid_route_to_guide(units_page, grid_route)})

    return {
        "reading_route": {
            "schema_version": "1.0",
            "generator": {
                "name": "comic-reading-engine",
                "version": project_version(engine_root),
            },
            "coordinate_system": "normalized_top_left",
            "bbox_format": "xyxy",
            "reference_viewport_points": list(REFERENCE_VIEWPORT),
            "default_zoom_multiplier": GRID_ZOOM_MULTIPLIER,
            "reading_direction": "rtl",
            "profile": "grid_route_production_v2",
            "model_versions": {
                "panel": "mask2former_integrated_v1",
                "order": "reading_order_integrated_v1",
                "candidate_postprocessing": "candidate_action_integrated_v1",
                "candidate_generator": "combined_onepage_frame_v3",
                "full_page_gate": "full_page_binary_v2",
                "row_boundary": "row34_boundary_heatmap_v3",
                "safe_row4_recovery": "row34_safe_recovery_v4",
                "grid_route": "grid_route_ranker_schema_1.6",
            },
        },
        "pages": pages,
    }


def grid_route_to_guide(units_page: dict[str, Any], route: dict[str, Any]) -> dict[str, Any]:
    rows, columns = [int(value) for value in route.get("grid", [3, 3])]
    mode = "page" if route.get("route_mode") == "full_page" else "guided"
    centers = route.get("centers_norm", [])
    cells = route.get("route", [])
    steps = []
    if mode == "guided":
        if not centers or len(centers) != len(cells):
            raise ValueError("Grid route centers and cells do not match")
        for index, (cell, center) in enumerate(zip(cells, centers), 1):
            row, column = parse_grid_cell(str(cell), rows, columns)
            steps.append({
                "step_id": f"p{int(units_page['page_index']):04d}_s{index:03d}",
                "unit_id": f"grid_{cell}", "panel_order": index,
                "segment_index": 1, "segment_count": 1, "unit_type": "viewport_grid",
                "source_bbox_norm": [column / columns, row / rows, (column + 1) / columns, (row + 1) / rows],
                "center_norm": [float(center[0]), float(center[1])],
                "zoom_multiplier": GRID_ZOOM_MULTIPLIER, "attention_boxes_norm": [],
                "confidence": round(float(route.get("ranker_confidence") or 0.0), 6),
                "reason": str(route.get("reason", "grid_route_production_v2")),
                "transition": {"duration_ms": 280, "curve": "ease_in_out"},
            })
    return {
        "schema_version": "1.1", "mode": mode,
        "reason": str(route.get("reason", "grid_route_production_v2")),
        "coordinate_source": {"width": int(units_page["width"]), "height": int(units_page["height"]), "orientation_applied": True},
        "quality": {
            "panel_count": int(route.get("panel_count", len(units_page.get("reading_units", [])))),
            "panel_confidence": None, "order_confidence": route.get("ranker_confidence"),
            "requires_review": bool(route.get("row_needs_review", False)), "warnings": [],
            "predicted_rows": route.get("predicted_rows"), "row_source": route.get("row_source"),
        },
        "grid": [rows, columns], "route_key": route.get("route_key"), "steps": steps,
        "inference": {key: route.get(key) for key in ("schema_version", "full_page_probability", "panel_predicted_rows", "row_auto_commit", "row34_consensus", "row34_safe_recovery_shadow") if key in route},
    }


def parse_grid_cell(cell: str, rows: int, columns: int) -> tuple[int, int]:
    if not cell.startswith("r") or "c" not in cell:
        raise ValueError(f"Invalid grid cell: {cell}")
    row_text, column_text = cell[1:].split("c", 1)
    row, column = int(row_text), int(column_text)
    if not (0 <= row < rows and 0 <= column < columns):
        raise ValueError(f"Grid cell outside grid: {cell} in {rows}x{columns}")
    return row, column


def route_to_guide(units_page: dict[str, Any], route: Any) -> dict[str, Any]:
    width = int(units_page["width"])
    height = int(units_page["height"])
    units_by_id = {str(unit["id"]): unit for unit in units_page.get("reading_units", [])}
    confidences = [float(unit.get("confidence", 0.0)) for unit in units_by_id.values()]
    guided = route.mode == "guided"
    steps = [
        step_to_json(step, units_by_id.get(str(step.unit_id), {}), width, height)
        for step in route.steps
    ] if guided else []
    return {
        "schema_version": "1.0",
        "mode": route.mode,
        "reason": route.reason,
        "coordinate_source": {
            "width": width,
            "height": height,
            "orientation_applied": True,
        },
        "quality": {
            "panel_count": len(units_by_id),
            "panel_confidence": round(min(confidences), 6) if confidences else 0.0,
            "order_confidence": None,
            "requires_review": not guided,
            "warnings": [],
        },
        "steps": steps,
    }


def step_to_json(
    step: Any, unit: dict[str, Any], width: int, height: int
) -> dict[str, Any]:
    fit_width_zoom = REFERENCE_VIEWPORT[0] / width
    result: dict[str, Any] = {
        "step_id": f"p{step.order:04d}_s{step.segment_index:03d}",
        "unit_id": str(step.unit_id),
        "panel_order": int(step.order),
        "segment_index": int(step.segment_index),
        "segment_count": int(step.segment_count),
        "unit_type": str(step.unit_type),
        "source_bbox_norm": normalize_bbox(step.source_bbox, width, height),
        "center_norm": normalize_point(step.center, width, height),
        "zoom_multiplier": round(float(step.zoom) / fit_width_zoom, 6),
        "attention_boxes_norm": [
            normalize_bbox(box, width, height)
            for box in unit.get("attention_boxes", [])
            if isinstance(box, (list, tuple)) and len(box) >= 4
        ],
        "confidence": round(float(step.confidence), 6),
        "reason": str(step.reason),
        "transition": {"duration_ms": 280, "curve": "ease_in_out"},
    }
    polygon = unit.get("frame_polygon")
    if isinstance(polygon, list) and polygon:
        result["source_polygon_norm"] = [
            normalize_point(point, width, height)
            for point in polygon
            if isinstance(point, (list, tuple)) and len(point) >= 2
        ]
    return result


def normalize_point(point: Any, width: int, height: int) -> list[float]:
    return [normalized(float(point[0]), width), normalized(float(point[1]), height)]


def normalize_bbox(box: Any, width: int, height: int) -> list[float]:
    return [
        normalized(float(box[0]), width),
        normalized(float(box[1]), height),
        normalized(float(box[2]), width),
        normalized(float(box[3]), height),
    ]


def normalized(value: float, extent: int) -> float:
    return round(max(0.0, min(1.0, value / max(1, extent))), 8)


def project_version(engine_root: Path) -> str:
    pyproject = engine_root / "pyproject.toml"
    if pyproject.is_file():
        for line in pyproject.read_text(encoding="utf-8").splitlines():
            if line.strip().startswith("version") and "=" in line:
                return line.split("=", 1)[1].strip().strip('"\'')
    return "unknown"


if __name__ == "__main__":
    raise SystemExit(main())
