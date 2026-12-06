# Fixture of the domain tokens. Keep this file ASCII-only: the semantic tokens tests equate
# byte offsets with LSP character offsets.
from odoo import fields, models


class SemTokensDomain(models.Model):
    _name = 'sem.tokens.domain'
    _description = 'Semantic Tokens Domain'

    state = fields.Char()
    bom_id = fields.Many2one('sem.tokens.domain')
    parent_id = fields.Many2one('sem.tokens.domain')
    other_id = fields.Many2one('sem.tokens.other')
    linked_id = fields.Many2one('sem.tokens.domain', domain="[('bom_id', '=', bom_id), ('parent_id', '=', False)]")
    path_id = fields.Many2one('sem.tokens.domain', domain="[('other_id.other_name', '=', 1)]")
    broken_path_id = fields.Many2one('sem.tokens.domain', domain="[('other_id.no_such.other_name', '=', 1)]")
    list_id = fields.Many2one(comodel_name='sem.tokens.domain', domain=[('state', '=', 'draft')])
    other_dom_id = fields.Many2one('sem.tokens.other', domain="[('other_name', '=', 'x'), ('state', '=', 'draft')]")
    invalid_id = fields.Many2one('sem.tokens.domain', domain="[('state', '=', ")
    char_value = fields.Char('Label', domain="[('state', '=', 'draft')]")

    def search_domain(self):
        return self.search([('state', '=', 'draft'), ('other_id.other_name', '=', 1)])
