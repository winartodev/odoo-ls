from odoo import models, fields


class LambdaListChild(models.Model):
    _name = 'lambda.list.child'

    list_lines_id = fields.One2many(
        comodel_name='lambda.section',
        inverse_name='bom_id',
        string='Sections',
        domain=[('bom_id', '=', False), ('parent_id', '=', False), ('name', '=', False)],
    )
    list_path_id = fields.Many2one('lambda.owner', domain=[('partner_id.country_id', '=', 1), ('partner_id.nope', '=', 1)])
    list_logic_id = fields.Many2one('lambda.section', domain=['|', ('bom_id', '=', 1), '!', ('parent_id', '=', 1)])
    list_tuple_id = fields.Many2one('lambda.section', ui_domain=(('bom_id', '=', 1),))
    list_plus_id = fields.Many2one('lambda.section', domain=[('name', '=', 1)] + [('parent_id', '=', 2)])
    list_accent_id = fields.Many2one('lambda.section', domain=[('name', '=', 'été'), ('parent_id', '=', 1)])
    list_broken_id = fields.Many2one('lambda.section', domain=[('bom_id', '=', ])
    list_after_broken_id = fields.Many2one('lambda.section', domain=[('parent_id', '=', 1)])
    list_typing_id = fields.Many2one('lambda.section', domain=[('bom_id', '=', 1)])
