# Source this before using the harness Office runtime in a bash command:
#   source "$HOME/.harness/office/env.sh"
#
# Each harness bash call starts a fresh shell, so source it in every command
# that runs python, node, soffice, pdftoppm or pandoc for Office work.

export OFFICE_HOME="${OFFICE_HOME:-$HOME/.harness/office}"
export PYTHONDONTWRITEBYTECODE=1
export SAL_USE_VCLPLUGIN=svp

# Prefer the managed runtime's bin (python/python3, soffice wrapper) first.
# Homebrew's bin is added so poppler (pdftoppm) and pandoc are found even when
# the login shell's PATH does not include it.
_office_paths="$OFFICE_HOME/bin:/opt/homebrew/bin:/usr/local/bin"
case ":$PATH:" in
  *":$OFFICE_HOME/bin:"*) ;;
  *) export PATH="$_office_paths:$PATH" ;;
esac
unset _office_paths

# Node modules (docx, pptxgenjs, react-icons, sharp, ...) installed for the skills.
export NODE_PATH="$OFFICE_HOME/node/node_modules${NODE_PATH:+:$NODE_PATH}"
