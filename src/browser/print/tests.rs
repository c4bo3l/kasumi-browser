use super::{lp_arguments, parse_default_printer, parse_lpstat_printers};
use crate::events::{BrowserEventSender, PrintOptions, PrintPaperSize};

#[test]
fn parses_cups_destinations_and_default() {
    let output = "printer Office is idle\nprinter Lab disabled since Mon\nprinter Office is idle\n";
    assert_eq!(
        parse_lpstat_printers(output),
        vec!["Office".to_string(), "Lab".to_string()]
    );
    assert_eq!(
        parse_default_printer("system default destination: Office\n"),
        "Office"
    );
    assert_eq!(parse_default_printer("no default"), "");
}

#[test]
fn print_options_are_clamped_before_use() {
    let options = PrintOptions {
        printer: "  Office  ".to_string(),
        paper: PrintPaperSize::A4,
        copies: 5000,
        landscape: true,
        color: false,
        selection_only: true,
    }
    .sanitized();
    assert_eq!(options.printer, "Office");
    assert_eq!(options.copies, 999);
    assert_eq!(options.paper, PrintPaperSize::A4);
}

#[test]
fn lp_arguments_include_selected_destination_and_options() {
    let options = PrintOptions {
        printer: "Office".to_string(),
        paper: PrintPaperSize::A4,
        copies: 2,
        landscape: true,
        color: false,
        selection_only: false,
    };
    assert_eq!(
        lp_arguments(&options, "Kasumi", "/tmp/page.pdf"),
        vec![
            "-d",
            "Office",
            "-n",
            "2",
            "-o",
            "landscape",
            "-o",
            "monochrome",
            "-t",
            "Kasumi",
            "/tmp/page.pdf",
        ]
    );
}

#[test]
fn print_handler_implements_cef_callbacks() {
    let (event_sender, _events) = crossbeam_channel::unbounded();
    let event_sender = BrowserEventSender::new(event_sender, || {});
    let (_options, options_receiver) = crossbeam_channel::unbounded();
    let handler = super::TabPrintHandler::new(42, event_sender, options_receiver);
    let _ = handler;
}

#[test]
fn lpstat_parsers_ignore_malformed_and_blank_lines() {
    assert!(parse_lpstat_printers("").is_empty());
    assert!(parse_lpstat_printers("\n\nnot a printer line\nprinter  \n").is_empty());
    assert_eq!(
        parse_lpstat_printers("printer A is idle\nprinter B disabled since x\nprinter C is idle\n"),
        vec!["A".to_string(), "B".to_string(), "C".to_string()]
    );
    assert_eq!(parse_default_printer(""), "");
    assert_eq!(parse_default_printer("   "), "");
    assert_eq!(
        parse_default_printer("system default destination:   Office  \n"),
        "Office"
    );
}

#[test]
fn print_option_clamping_handles_zero_and_upper_boundaries() {
    for (input, expected) in [(0, 1), (1, 1), (999, 999), (1000, 999), (u32::MAX, 999)] {
        let options = PrintOptions {
            printer: "  Office  ".to_string(),
            copies: input,
            ..PrintOptions::default()
        }
        .sanitized();
        assert_eq!(options.copies, expected, "copies {input}");
    }
    let empty = PrintOptions {
        printer: "   ".to_string(),
        ..PrintOptions::default()
    }
    .sanitized();
    assert!(empty.printer.is_empty());
    assert_eq!(PrintPaperSize::Letter, empty.paper);
    assert!(!empty.landscape);
    assert!(empty.color);
    assert!(!empty.selection_only);
}

#[test]
fn lp_arguments_cover_optional_fields_and_leading_dash_printer() {
    let minimal = lp_arguments(
        &PrintOptions {
            printer: String::new(),
            copies: 0,
            color: true,
            landscape: false,
            ..PrintOptions::default()
        },
        "",
        "/tmp/page.pdf",
    );
    assert_eq!(minimal, vec!["-n", "1", "/tmp/page.pdf"]);

    let colored = lp_arguments(
        &PrintOptions {
            printer: "-evil".to_string(),
            copies: 3,
            color: true,
            landscape: false,
            ..PrintOptions::default()
        },
        "Report",
        "/tmp/report.pdf",
    );
    assert_eq!(
        colored,
        vec!["-d", "-evil", "-n", "3", "-t", "Report", "/tmp/report.pdf"]
    );
    assert_eq!(colored[0], "-d", "printer always follows the -d flag");
}
