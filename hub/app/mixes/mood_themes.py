"""Daily themes use recording descriptors only. Taste ranks songs within each theme."""

THEMES = {
    "dancefloor": ("На танцпол", lambda f: f.dance >= .65 and f.energy >= .53 and f.valence >= .48),
    "unplugged": ("Без спешки", lambda f: f.acoustic >= .38 and f.energy <= .58),
    "tension": ("На взводе", lambda f: f.energy >= .74 and f.valence <= .42 and f.dance < .57),
    "sunrise": ("Рассвет", lambda f: .35 <= f.energy <= .68 and f.valence >= .6),
    "midnight": ("Ночной город", lambda f: f.dance >= .56 and f.valence <= .41 and .4 <= f.energy <= .78),
    "motion": ("В движении", lambda f: f.dance >= .53 and f.energy >= .73 and f.acoustic < .18),
    "wordless": ("Без слов", lambda f: f.instrumental >= .8 and f.speech < .08),
    "rain": ("После дождя", lambda f: f.energy <= .56 and f.valence <= .38 and f.dance < .58),
    "groove": ("Мягкий грув", lambda f: f.dance >= .65 and .32 <= f.energy <= .62 and f.speech < .13),
    "rush": ("На полной", lambda f: f.energy >= .83 and f.valence >= .48 and f.dance < .62),
}


def matching(features):
    return tuple(key for key, (_, matches) in THEMES.items() if matches(features))
