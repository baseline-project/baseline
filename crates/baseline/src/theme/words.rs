//! The theme's own words (skip link, breadcrumbs, contact labels, pager, the search box, the
//! not-found page…), in the languages Baseline ships them in. A page in another language gets English,
//! marked `lang="en"` where markup allows (WCAG 3.1.2).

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
};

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
}
