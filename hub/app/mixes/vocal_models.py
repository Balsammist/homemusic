"""Language validation and filtering without catalog or storage access."""

from __future__ import annotations

import re
from typing import Literal

from pydantic import BaseModel, Field, model_validator

_LANGUAGE_ALIASES = {
    "eng": "en",
    "rus": "ru",
    "deu": "de",
    "ger": "de",
    "fra": "fr",
    "fre": "fr",
    "spa": "es",
    "ukr": "uk",
    "jpn": "ja",
    "zho": "zh",
    "chi": "zh",
}
MIN_CONFIDENCE = 0.80


def language_code(value: str) -> str:
    cleaned = value.strip().replace("_", "-").lower()
    if not re.fullmatch(r"[a-z]{2,3}(?:-[a-z0-9]{1,8})*", cleaned):
        raise ValueError("use a two- or three-letter language code")
    primary = cleaned.split("-")[0]
    if primary in {"und", "mul", "zxx", "mis"}:
        raise ValueError("use the vocal status to express missing or non-linguistic content")
    return _LANGUAGE_ALIASES.get(primary, primary)


def language_codes(values: list[str]) -> list[str]:
    return sorted({language_code(value) for value in values})


class VocalLabel(BaseModel):
    status: Literal["vocal", "instrumental", "unknown"]
    vocal_languages: list[str] = Field(default_factory=list, max_length=12)

    @model_validator(mode="after")
    def validate_status(self) -> VocalLabel:
        self.vocal_languages = language_codes(self.vocal_languages)
        if bool(self.vocal_languages) != (self.status == "vocal"):
            raise ValueError("vocal tracks require languages; instrumental and unknown tracks have none")
        return self


class VocalObservation(VocalLabel):
    language_source: str
    language_confidence: float = Field(ge=0, le=1)
    feature_version: int = 1


class LanguagePolicy(BaseModel):
    mode: Literal["any", "auto", "strict"]
    languages: list[str] = Field(default_factory=list, max_length=12)
    allow_instrumental: bool = False
    allow_mixed: bool = False
    allow_unknown: bool = False

    @model_validator(mode="after")
    def validate_mode(self) -> LanguagePolicy:
        self.languages = language_codes(self.languages)
        if self.mode == "strict" and not self.languages and not self.allow_instrumental:
            raise ValueError("strict mode requires at least one language")
        if self.mode == "any" and self.languages:
            raise ValueError("any mode does not take language preferences")
        if self.mode == "auto" and len(self.languages) > 1:
            raise ValueError("auto mode accepts at most one language preference")
        return self

    def accepts(self, observation: VocalObservation) -> bool:
        if self.mode != "strict":
            return True
        if observation.language_confidence < MIN_CONFIDENCE or observation.status == "unknown":
            return self.allow_unknown
        if observation.status == "instrumental":
            return self.allow_instrumental
        codes = set(observation.vocal_languages)
        return (self.allow_mixed or len(codes) == 1) and codes.issubset(self.languages)
