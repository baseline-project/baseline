//! The theme's own words (skip link, breadcrumbs, contact labels, pager, the search box, the
//! not-found page…), in the languages Baseline ships them in. A page in another language gets English,
//! marked `lang="en"` where markup allows (WCAG 3.1.2).

use chrono::{Datelike, NaiveDate};

/// One language's set.
pub struct Words {
    /// The words' own language.
    pub lang: &'static str,
    pub skip: &'static str,
    pub home: &'static str,
    pub breadcrumb: &'static str,
    pub language: &'static str,
    pub more_on_site: &'static str,
    pub notice: &'static str,
    pub urgent: &'static str,
    pub urgent_notice: &'static str,
    pub contact: &'static str,
    pub email: &'static str,
    pub phone: &'static str,
    pub hours: &'static str,
    pub address: &'static str,
    pub related: &'static str,
    pub details: &'static str,
    pub previous: &'static str,
    pub next: &'static str,
    /// "Page {page} of {pages}".
    pub page_of: &'static str,
    /// "More of {listing}" (the pager's name).
    pub more_of: &'static str,
    /// " page of {listing}" after Previous / Next, for screen readers.
    pub page_of_listing: &'static str,
    pub warning: &'static str,
    pub good_news: &'static str,
    /// The not-found page: its heading, what it says, and its link home.
    pub not_found: &'static str,
    pub not_found_text: &'static str,
    pub go_home: &'static str,
    /// The search box: its label when the site gave it none, and its button.
    pub search_this_site: &'static str,
    pub search: &'static str,
    /// The header's menu button on phones, and the one that closes it.
    pub menu: &'static str,
    pub close: &'static str,
    /// January to December, as in the middle of a sentence.
    pub months: [&'static str; 12],
    pub months_short: [&'static str; 12],
    /// Sunday to Saturday.
    pub weekdays: [&'static str; 7],
    pub weekdays_short: [&'static str; 7],
    /// How a date is put together from `{d}`, `{month}`, `{weekday}` and `{y}`
    /// ([`Words::month_year`], [`Words::month_day`], [`Words::weekday_day`], [`Words::long_day`]).
    pub month_year: &'static str,
    pub month_day: &'static str,
    pub weekday_day: &'static str,
    pub long_day: &'static str,
    /// A calendar's months (`listings::calendar`): the name of its links, the links, and what a
    /// screen reader hears after each: "Previous" + " month, December 2026".
    pub month: &'static str,
    pub previous_month: &'static str,
    pub next_month: &'static str,
    pub to_month: &'static str,
    /// "Nothing on the calendar in {month}."
    pub calendar_empty: &'static str,
    pub add_to_calendar: &'static str,
    pub subscribe: &'static str,
    pub calendar_file: &'static str,
    /// The search page (`search::terms`): its heading, what it says it found ("{n}", "{q}"),
    /// and the choice of one type.
    pub search_heading: &'static str,
    pub result_one: &'static str,
    pub results_many: &'static str,
    pub results_over: &'static str,
    pub results_none: &'static str,
    pub show: &'static str,
    pub all: &'static str,
    pub document: &'static str,
    pub documents: &'static str,
    pub result_pages: &'static str,
    pub sort_by: &'static str,
    pub best_match: &'static str,
    pub newest_first: &'static str,
    pub previous_page: &'static str,
    pub next_page: &'static str,
    /// What it offers when it finds nothing.
    pub search_tips: &'static str,
    pub tips: [&'static str; 3],
    pub search_contact: &'static str,
}

pub const EN: Words = Words {
    lang: "en",
    skip: "Skip to main content",
    home: "Home",
    breadcrumb: "Breadcrumb",
    language: "Language",
    more_on_site: "More on this site",
    notice: "Notice",
    urgent: "Urgent",
    urgent_notice: "Urgent notice",
    contact: "Contact",
    email: "Email",
    phone: "Phone",
    hours: "Hours",
    address: "Address",
    related: "Related",
    details: "Details",
    previous: "Previous",
    next: "Next",
    page_of: "Page {page} of {pages}",
    more_of: "More of {listing}",
    page_of_listing: " page of {listing}",
    warning: "Warning",
    good_news: "Good news",
    not_found: "Page not found",
    not_found_text: "There is no page at this address.",
    go_home: "Go to the home page",
    search_this_site: "Search this site",
    search: "Search",
    menu: "Menu",
    close: "Close",
    months: [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ],
    months_short: [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ],
    weekdays: [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ],
    weekdays_short: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
    month_year: "{month} {y}",
    month_day: "{month} {d}",
    weekday_day: "{weekday}, {month} {d}",
    long_day: "{month} {d}, {y}",
    month: "Month",
    previous_month: "Previous",
    next_month: "Next",
    to_month: " month, {month}",
    calendar_empty: "Nothing on the calendar in {month}.",
    add_to_calendar: "Add to calendar",
    subscribe: "Subscribe to this calendar",
    calendar_file: "Calendar file (.ics)",
    search_heading: "Search",
    result_one: "1 result for “{q}”",
    results_many: "{n} results for “{q}”",
    results_over: "More than {n} results for “{q}”",
    results_none: "Nothing found for “{q}”",
    show: "Show",
    all: "All",
    document: "Document",
    documents: "Documents",
    result_pages: "Search result pages",
    sort_by: "Sort by",
    best_match: "Best match",
    newest_first: "Newest first",
    previous_page: "Previous page",
    next_page: "Next page",
    search_tips: "Search tips",
    tips: [
        "Check the spelling.",
        "Use fewer words, or more general ones.",
        "Try another word for the same thing.",
    ],
    search_contact: "If you still cannot find it, the contact details at the foot of this page will reach someone who can help.",
};

pub const ES: Words = Words {
    lang: "es",
    skip: "Ir al contenido principal",
    home: "Inicio",
    breadcrumb: "Ruta de navegación",
    language: "Idioma",
    more_on_site: "Más en este sitio",
    notice: "Aviso",
    urgent: "Urgente",
    urgent_notice: "Aviso urgente",
    contact: "Contacto",
    email: "Correo electrónico",
    phone: "Teléfono",
    hours: "Horario",
    address: "Dirección",
    related: "Relacionado",
    details: "Detalles",
    previous: "Anterior",
    next: "Siguiente",
    page_of: "Página {page} de {pages}",
    more_of: "Más de {listing}",
    page_of_listing: " página de {listing}",
    warning: "Advertencia",
    good_news: "Buenas noticias",
    not_found: "Página no encontrada",
    not_found_text: "No hay ninguna página en esta dirección.",
    go_home: "Ir a la página de inicio",
    search_this_site: "Buscar en este sitio",
    search: "Buscar",
    menu: "Menú",
    close: "Cerrar",
    months: [
        "enero",
        "febrero",
        "marzo",
        "abril",
        "mayo",
        "junio",
        "julio",
        "agosto",
        "septiembre",
        "octubre",
        "noviembre",
        "diciembre",
    ],
    months_short: [
        "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
    ],
    weekdays: [
        "domingo",
        "lunes",
        "martes",
        "miércoles",
        "jueves",
        "viernes",
        "sábado",
    ],
    weekdays_short: ["dom", "lun", "mar", "mié", "jue", "vie", "sáb"],
    month_year: "{month} de {y}",
    month_day: "{d} de {month}",
    weekday_day: "{weekday}, {d} de {month}",
    long_day: "{d} de {month} de {y}",
    month: "Mes",
    previous_month: "Anterior",
    next_month: "Siguiente",
    to_month: ": {month}",
    calendar_empty: "No hay nada en el calendario en {month}.",
    add_to_calendar: "Añadir al calendario",
    subscribe: "Suscribirse a este calendario",
    calendar_file: "Archivo de calendario (.ics)",
    search_heading: "Búsqueda",
    result_one: "1 resultado para “{q}”",
    results_many: "{n} resultados para “{q}”",
    results_over: "Más de {n} resultados para “{q}”",
    results_none: "No se encontró nada para “{q}”",
    show: "Mostrar",
    all: "Todo",
    document: "Documento",
    documents: "Documentos",
    result_pages: "Páginas de resultados",
    sort_by: "Ordenar por",
    best_match: "Más relevantes",
    newest_first: "Más recientes primero",
    previous_page: "Página anterior",
    next_page: "Página siguiente",
    search_tips: "Consejos de búsqueda",
    tips: [
        "Revise la ortografía.",
        "Use menos palabras o palabras más generales.",
        "Pruebe otra palabra para lo mismo.",
    ],
    search_contact: "Si aún no lo encuentra, los datos de contacto al pie de esta página le pondrán en contacto con alguien que puede ayudar.",
};

pub const PT: Words = Words {
    lang: "pt",
    skip: "Ir para o conteúdo principal",
    home: "Início",
    breadcrumb: "Trilha de navegação",
    language: "Idioma",
    more_on_site: "Mais neste site",
    notice: "Aviso",
    urgent: "Urgente",
    urgent_notice: "Aviso urgente",
    contact: "Contato",
    email: "E-mail",
    phone: "Telefone",
    hours: "Horário",
    address: "Endereço",
    related: "Relacionado",
    details: "Detalhes",
    previous: "Anterior",
    next: "Próxima",
    page_of: "Página {page} de {pages}",
    more_of: "Mais de {listing}",
    page_of_listing: " página de {listing}",
    warning: "Atenção",
    good_news: "Boas notícias",
    not_found: "Página não encontrada",
    not_found_text: "Não há nenhuma página neste endereço.",
    go_home: "Ir para a página inicial",
    search_this_site: "Pesquisar neste site",
    search: "Pesquisar",
    menu: "Menu",
    close: "Fechar",
    months: [
        "janeiro",
        "fevereiro",
        "março",
        "abril",
        "maio",
        "junho",
        "julho",
        "agosto",
        "setembro",
        "outubro",
        "novembro",
        "dezembro",
    ],
    months_short: [
        "jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.",
        "dez.",
    ],
    weekdays: [
        "domingo",
        "segunda-feira",
        "terça-feira",
        "quarta-feira",
        "quinta-feira",
        "sexta-feira",
        "sábado",
    ],
    weekdays_short: ["dom.", "seg.", "ter.", "qua.", "qui.", "sex.", "sáb."],
    month_year: "{month} de {y}",
    month_day: "{d} de {month}",
    weekday_day: "{weekday}, {d} de {month}",
    long_day: "{d} de {month} de {y}",
    month: "Mês",
    previous_month: "Anterior",
    next_month: "Próximo",
    to_month: ": {month}",
    calendar_empty: "Não há nada no calendário em {month}.",
    add_to_calendar: "Adicionar ao calendário",
    subscribe: "Assinar este calendário",
    calendar_file: "Arquivo de calendário (.ics)",
    search_heading: "Pesquisa",
    result_one: "1 resultado para “{q}”",
    results_many: "{n} resultados para “{q}”",
    results_over: "Mais de {n} resultados para “{q}”",
    results_none: "Nada encontrado para “{q}”",
    show: "Mostrar",
    all: "Tudo",
    document: "Documento",
    documents: "Documentos",
    result_pages: "Páginas de resultados",
    sort_by: "Ordenar por",
    best_match: "Mais relevantes",
    newest_first: "Mais recentes primeiro",
    previous_page: "Página anterior",
    next_page: "Próxima página",
    search_tips: "Dicas de pesquisa",
    tips: [
        "Verifique a ortografia.",
        "Use menos palavras ou palavras mais gerais.",
        "Tente outra palavra para a mesma coisa.",
    ],
    search_contact: "Se ainda não encontrar, os contatos no rodapé desta página levam a alguém que pode ajudar.",
};

pub const FR: Words = Words {
    lang: "fr",
    skip: "Aller au contenu principal",
    home: "Accueil",
    breadcrumb: "Fil d’Ariane",
    language: "Langue",
    more_on_site: "Plus sur ce site",
    notice: "Avis",
    urgent: "Urgent",
    urgent_notice: "Avis urgent",
    contact: "Contact",
    email: "Courriel",
    phone: "Téléphone",
    hours: "Heures",
    address: "Adresse",
    related: "Voir aussi",
    details: "Détails",
    previous: "Précédente",
    next: "Suivante",
    page_of: "Page {page} sur {pages}",
    more_of: "Suite de {listing}",
    page_of_listing: " page de {listing}",
    warning: "Attention",
    good_news: "Bonne nouvelle",
    not_found: "Page introuvable",
    not_found_text: "Il n’y a pas de page à cette adresse.",
    go_home: "Aller à la page d’accueil",
    search_this_site: "Rechercher sur ce site",
    search: "Rechercher",
    menu: "Menu",
    close: "Fermer",
    months: [
        "janvier",
        "février",
        "mars",
        "avril",
        "mai",
        "juin",
        "juillet",
        "août",
        "septembre",
        "octobre",
        "novembre",
        "décembre",
    ],
    months_short: [
        "janv.", "févr.", "mars", "avr.", "mai", "juin", "juill.", "août", "sept.", "oct.", "nov.",
        "déc.",
    ],
    weekdays: [
        "dimanche", "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi",
    ],
    weekdays_short: ["dim.", "lun.", "mar.", "mer.", "jeu.", "ven.", "sam."],
    month_year: "{month} {y}",
    month_day: "{d} {month}",
    weekday_day: "{weekday} {d} {month}",
    long_day: "{d} {month} {y}",
    month: "Mois",
    previous_month: "Précédent",
    next_month: "Suivant",
    to_month: " : {month}",
    calendar_empty: "Rien au calendrier en {month}.",
    add_to_calendar: "Ajouter au calendrier",
    subscribe: "S’abonner à ce calendrier",
    calendar_file: "Fichier de calendrier (.ics)",
    search_heading: "Recherche",
    result_one: "1 résultat pour «\u{a0}{q}\u{a0}»",
    results_many: "{n} résultats pour «\u{a0}{q}\u{a0}»",
    results_over: "Plus de {n} résultats pour «\u{a0}{q}\u{a0}»",
    results_none: "Aucun résultat pour «\u{a0}{q}\u{a0}»",
    show: "Afficher",
    all: "Tout",
    document: "Document",
    documents: "Documents",
    result_pages: "Pages de résultats",
    sort_by: "Trier par",
    best_match: "Pertinence",
    newest_first: "Les plus récents d’abord",
    previous_page: "Page précédente",
    next_page: "Page suivante",
    search_tips: "Conseils de recherche",
    tips: [
        "Vérifiez l’orthographe.",
        "Utilisez moins de mots, ou des mots plus généraux.",
        "Essayez un autre mot pour la même chose.",
    ],
    search_contact: "Si vous ne trouvez toujours pas, les coordonnées au bas de cette page vous mettront en contact avec quelqu’un qui peut vous aider.",
};

pub const DE: Words = Words {
    lang: "de",
    skip: "Zum Hauptinhalt springen",
    home: "Startseite",
    breadcrumb: "Brotkrumen",
    language: "Sprache",
    more_on_site: "Mehr auf dieser Website",
    notice: "Hinweis",
    urgent: "Dringend",
    urgent_notice: "Dringender Hinweis",
    contact: "Kontakt",
    email: "E-Mail",
    phone: "Telefon",
    hours: "Öffnungszeiten",
    address: "Adresse",
    related: "Siehe auch",
    details: "Details",
    previous: "Zurück",
    next: "Weiter",
    page_of: "Seite {page} von {pages}",
    more_of: "Mehr von {listing}",
    page_of_listing: " Seite von {listing}",
    warning: "Warnung",
    good_news: "Gute Nachricht",
    not_found: "Seite nicht gefunden",
    not_found_text: "Unter dieser Adresse gibt es keine Seite.",
    go_home: "Zur Startseite",
    search_this_site: "Diese Website durchsuchen",
    search: "Suchen",
    menu: "Menü",
    close: "Schließen",
    months: [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ],
    months_short: [
        "Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.", "Nov.",
        "Dez.",
    ],
    weekdays: [
        "Sonntag",
        "Montag",
        "Dienstag",
        "Mittwoch",
        "Donnerstag",
        "Freitag",
        "Samstag",
    ],
    weekdays_short: ["So", "Mo", "Di", "Mi", "Do", "Fr", "Sa"],
    month_year: "{month} {y}",
    month_day: "{d}. {month}",
    weekday_day: "{weekday}, {d}. {month}",
    long_day: "{d}. {month} {y}",
    month: "Monat",
    previous_month: "Zurück",
    next_month: "Weiter",
    to_month: ": {month}",
    calendar_empty: "Im {month} steht nichts im Kalender.",
    add_to_calendar: "Zum Kalender hinzufügen",
    subscribe: "Diesen Kalender abonnieren",
    calendar_file: "Kalenderdatei (.ics)",
    search_heading: "Suche",
    result_one: "1 Ergebnis für „{q}“",
    results_many: "{n} Ergebnisse für „{q}“",
    results_over: "Mehr als {n} Ergebnisse für „{q}“",
    results_none: "Nichts gefunden für „{q}“",
    show: "Anzeigen",
    all: "Alle",
    document: "Dokument",
    documents: "Dokumente",
    result_pages: "Ergebnisseiten",
    sort_by: "Sortieren nach",
    best_match: "Beste Treffer",
    newest_first: "Neueste zuerst",
    previous_page: "Vorherige Seite",
    next_page: "Nächste Seite",
    search_tips: "Suchtipps",
    tips: [
        "Prüfen Sie die Schreibweise.",
        "Verwenden Sie weniger oder allgemeinere Wörter.",
        "Versuchen Sie ein anderes Wort für dieselbe Sache.",
    ],
    search_contact: "Wenn Sie es immer noch nicht finden, erreichen Sie über die Kontaktdaten am Ende dieser Seite jemanden, der helfen kann.",
};

/// `s` with a capital first letter, for the start of a heading or a line.
pub fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The words for a page in `lang` (by its primary subtag), English when Baseline has none.
pub fn for_lang(lang: &str) -> &'static Words {
    match lang.split('-').next().unwrap_or("") {
        "es" => &ES,
        "pt" => &PT,
        "fr" => &FR,
        "de" => &DE,
        _ => &EN,
    }
}

impl Words {
    /// ` lang="en"` when these words are not in `page_lang`, else nothing.
    pub fn attr(&self, page_lang: &str) -> String {
        if self.lang == page_lang.split('-').next().unwrap_or("") {
            String::new()
        } else {
            format!(" lang=\"{}\"", self.lang)
        }
    }

    /// A date in these words, from one of the patterns above. In French the first of the month
    /// is "1er".
    fn date(&self, pattern: &str, day: NaiveDate) -> String {
        let d = match day.day() {
            1 if self.lang == "fr" => "1er".to_owned(),
            d => d.to_string(),
        };
        pattern
            .replace(
                "{weekday}",
                self.weekdays[day.weekday().num_days_from_sunday() as usize],
            )
            .replace("{month}", self.months[day.month0() as usize])
            .replace("{d}", &d)
            .replace("{y}", &day.year().to_string())
    }

    /// "January 2027", "enero de 2027": as in the middle of a sentence ([`capital`] for a
    /// heading).
    pub fn month_year(&self, day: NaiveDate) -> String {
        self.date(self.month_year, day)
    }

    /// "January 11", "11 de enero".
    pub fn month_day(&self, day: NaiveDate) -> String {
        self.date(self.month_day, day)
    }

    /// "Monday, January 11", "Lunes, 11 de enero".
    pub fn weekday_day(&self, day: NaiveDate) -> String {
        capital(&self.date(self.weekday_day, day))
    }

    /// "January 7, 2027", "7 de enero de 2027".
    pub fn long_day(&self, day: NaiveDate) -> String {
        self.date(self.long_day, day)
    }

    /// "Jan 7, 2027", "7 ene 2027", "7. Jan. 2027": the parts of [`Words::short_day`], for
    /// markup that keeps them apart. The day, with what belongs to it ("7."), and the month.
    pub fn short_parts(&self, day: NaiveDate) -> (String, &'static str) {
        let d = match (self.lang, day.day()) {
            ("de", d) => format!("{d}."),
            ("fr", 1) => "1er".to_owned(),
            (_, d) => d.to_string(),
        };
        (d, self.months_short[day.month0() as usize])
    }

    /// Whether a short date starts with its month.
    pub fn month_first(&self) -> bool {
        self.lang == "en"
    }

    /// A short date's year, with what comes before it: ", 2027" or " 2027".
    pub fn short_year(&self, day: NaiveDate) -> String {
        let comma = if self.month_first() { "," } else { "" };
        format!("{comma} {}", day.year())
    }

    /// "Jan 7, 2027", "7 ene 2027".
    pub fn short_day(&self, day: NaiveDate) -> String {
        let (d, m) = self.short_parts(day);
        let (a, b) = if self.month_first() {
            (m, d.as_str())
        } else {
            (d.as_str(), m)
        };
        format!("{a} {b}{}", self.short_year(day))
    }

    /// A time of day (minutes after midnight) as text: "6 p.m.", "6:30 p.m."; on the 24-hour
    /// clock in the other languages: "18:30", "18 h 30", "18:30 Uhr". Its spaces do not break.
    pub fn time(&self, minutes: u16) -> String {
        let (h, m) = (minutes / 60 % 24, minutes % 60);
        match self.lang {
            "en" => {
                let half = if h < 12 { "a.m." } else { "p.m." };
                let h = if h % 12 == 0 { 12 } else { h % 12 };
                if m == 0 {
                    format!("{h}\u{a0}{half}")
                } else {
                    format!("{h}:{m:02}\u{a0}{half}")
                }
            }
            "fr" if m == 0 => format!("{h}\u{a0}h"),
            "fr" => format!("{h}\u{a0}h\u{a0}{m:02}"),
            "de" => format!("{h}:{m:02}\u{a0}Uhr"),
            _ => format!("{h}:{m:02}"),
        }
    }

    /// `word` as HTML text, wrapped in a `<span lang>` when it is not in `page_lang`.
    pub fn html(&self, word: &str, page_lang: &str) -> String {
        let a = self.attr(page_lang);
        let w = crate::content::html::escape(word);
        if a.is_empty() {
            w
        } else {
            format!("<span{a}>{w}</span>")
        }
    }
}

/// The words for the page being drawn (`theme::PAGE_LANG`), with the page's language.
pub fn current() -> (&'static Words, String) {
    match super::page_lang() {
        Some(p) => (for_lang(&p.lang), p.lang.clone()),
        None => {
            let l = crate::content::languages::default_cached();
            (for_lang(&l), l)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_say_when_they_are_in_another_language() {
        assert_eq!(for_lang("pt-BR").home, "Início");
        assert_eq!(for_lang("es").attr("es"), "");
        assert_eq!(for_lang("vi").attr("vi"), " lang=\"en\"");
        assert_eq!(
            for_lang("vi").html("Home", "vi"),
            "<span lang=\"en\">Home</span>"
        );
    }

    #[test]
    fn dates_and_times_read_as_each_language_writes_them() {
        let d = NaiveDate::from_ymd_opt(2027, 1, 11).unwrap();
        for (lang, month, line, long, day, evening) in [
            (
                "en",
                "January 2027",
                "Monday, January 11",
                "January 11, 2027",
                "January 11",
                "6:30 p.m.",
            ),
            (
                "es",
                "enero de 2027",
                "Lunes, 11 de enero",
                "11 de enero de 2027",
                "11 de enero",
                "18:30",
            ),
            (
                "pt",
                "janeiro de 2027",
                "Segunda-feira, 11 de janeiro",
                "11 de janeiro de 2027",
                "11 de janeiro",
                "18:30",
            ),
            (
                "fr",
                "janvier 2027",
                "Lundi 11 janvier",
                "11 janvier 2027",
                "11 janvier",
                "18 h 30",
            ),
            (
                "de",
                "Januar 2027",
                "Montag, 11. Januar",
                "11. Januar 2027",
                "11. Januar",
                "18:30 Uhr",
            ),
        ] {
            let w = for_lang(lang);
            assert_eq!(w.month_year(d), month);
            assert_eq!(w.weekday_day(d), line);
            assert_eq!(w.long_day(d), long);
            assert_eq!(w.month_day(d), day);
            assert_eq!(w.time(1110).replace('\u{a0}', " "), evening);
        }
        let short: Vec<String> = [&EN, &ES, &PT, &FR, &DE]
            .iter()
            .map(|w| w.short_day(d))
            .collect();
        assert_eq!(
            short,
            [
                "Jan 11, 2027",
                "11 ene 2027",
                "11 jan. 2027",
                "11 janv. 2027",
                "11. Jan. 2027"
            ]
        );
        let first = NaiveDate::from_ymd_opt(2027, 5, 1).unwrap();
        assert_eq!(FR.long_day(first), "1er mai 2027");
        assert_eq!(EN.time(0), "12\u{a0}a.m.");
        assert_eq!(EN.time(720), "12\u{a0}p.m.");
        assert_eq!(EN.time(1080), "6\u{a0}p.m.");
        assert_eq!(FR.time(1080), "18\u{a0}h");
        assert_eq!(capital("enero de 2027"), "Enero de 2027");
    }
}
