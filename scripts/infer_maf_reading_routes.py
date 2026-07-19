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
    bundle = export_bundle(engine_root, units_dir)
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
        engine_root / "src" / "manga_reading_engine" / "reading_route.py",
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


def export_bundle(engine_root: Path, units_dir: Path) -> dict[str, Any]:
    from manga_reading_engine.reading_route import plan_page_reading_route

    units_paths = sorted(units_dir.glob("*.units.json"), key=lambda path: path.name.lower())
    if not units_paths:
        raise RuntimeError(f"No units JSON was generated: {units_dir}")

    pages = []
    for page_index, units_path in enumerate(units_paths):
        units_page = json.loads(units_path.read_text(encoding="utf-8"))
        units_page["page_index"] = page_index
        route = plan_page_reading_route(
            units_page,
            screen_width=REFERENCE_VIEWPORT[0],
            screen_height=REFERENCE_VIEWPORT[1],
        )
        pages.append({"page_index": page_index, "guide": route_to_guide(units_page, route)})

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
            "default_zoom_multiplier": DEFAULT_ZOOM_MULTIPLIER,
            "reading_direction": "rtl",
            "model_versions": {
                "panel": "mask2former_integrated_v1",
                "order": "reading_order_integrated_v1",
                "candidate_postprocessing": "candidate_action_integrated_v1",
                "candidate_generator": "combined_onepage_frame_v3",
            },
        },
        "pages": pages,
    }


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
