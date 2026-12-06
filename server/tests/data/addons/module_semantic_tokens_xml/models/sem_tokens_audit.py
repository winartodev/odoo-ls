# Fixture of the tokens found by auditing the names with an Odoo meaning. Keep this file
# ASCII-only: the semantic tokens tests equate byte offsets with LSP character offsets.
from odoo import api, fields, models


class SemTokensAudit(models.Model):
    _name = 'sem.tokens.audit'
    _description = 'Semantic Tokens Audit'
    _inherit = 'sem.tokens.domain'
    _rec_name = 'title'
    _order = 'title desc, state'
    _inherits = {'sem.tokens.other': 'delegate_id'}

    title = fields.Char()
    delegate_id = fields.Many2one('sem.tokens.other', required=True)
    sibling_id = fields.Many2one('sem.tokens.audit')
    line_ids = fields.One2many('sem.tokens.domain', 'parent_id')
    named_line_ids = fields.One2many('sem.tokens.domain', inverse_name='bom_id')
    mirrored = fields.Char(related='other_id.other_name')
    computed = fields.Char(compute='_compute_computed', inverse='_inverse_computed', search='_search_computed')

    @api.depends('other_id.other_name', 'title')
    def _compute_computed(self):
        for rec in self:
            rec.computed = rec.title
        self.mapped('other_id.other_name')
        self.filtered(lambda audit: audit.title)
        self.filtered(lambda audit: audit.sibling_id.title)
        self.sorted(lambda audit: audit.title)
        self.sorted('title')
        self.filtered('title')

    def _inverse_computed(self):
        self.write({'title': 'x'})

    def _search_computed(self, operator, value):
        return [('title', operator, value)]

    @api.onchange('title')
    def _onchange_title(self):
        pass

    @api.constrains('title', 'sibling_id')
    def _check_title(self):
        pass

    def action_audit(self):
        pass


class SemTokensAuditDomains(models.Model):
    _name = 'sem.tokens.audit.domains'
    _description = 'Semantic Tokens Audit Domains'

    tuple_id = fields.Many2one('sem.tokens.domain', domain=(('bom_id', '=', 1), ('parent_id', '=', 2)))
    ui_list_id = fields.Many2one('sem.tokens.domain', ui_domain=[('state', '=', 'draft')])
    ui_string_id = fields.Many2one('sem.tokens.domain', ui_domain="[('parent_id', '=', 1)]")
    plus_id = fields.Many2one('sem.tokens.domain', domain=[('bom_id', '=', 1)] + [('state', '=', 'x')])
    logic_id = fields.Many2one('sem.tokens.domain', domain=['|', ('bom_id', '=', 1), ('no_such', '=', 2)])
    path_id = fields.Many2one('sem.tokens.domain', domain=[('other_id.other_name', '=', 1)])
    many_ids = fields.Many2many('sem.tokens.domain', domain=(('state', '=', 'x'),))
    plain_ids = fields.One2many('sem.tokens.domain', 'bom_id', domain=(('state', '=', 'x'),))
    char_value = fields.Char(domain=(('state', '=', 'x'),))
